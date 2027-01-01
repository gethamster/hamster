use super::super::merge_fixtures::{changed_at, work_of, working_thread};
use super::*;
use crate::{auth::CurrentUser, source::changes};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use std::{
    path::Path as FsPath,
    process::{Command, Stdio},
};
use studio_db::test_util::access_rules;

/// A fixture `git` in `root` with its own identity, so it never depends on the
/// machine's Git configuration.
fn fixture_git(root: &FsPath) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Source fixture")
        .env("GIT_AUTHOR_EMAIL", "source@localhost")
        .env("GIT_COMMITTER_NAME", "Source fixture")
        .env("GIT_COMMITTER_EMAIL", "source@localhost");
    command
}

pub(crate) fn git(root: &FsPath, args: &[&str]) -> anyhow::Result<String> {
    let output = fixture_git(root).args(args).output()?;
    anyhow::ensure!(
        output.status.success(),
        "fixture Git operation failed: {args:?}"
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

pub(crate) fn commit(root: &FsPath, contents: &str) -> anyhow::Result<String> {
    std::fs::write(root.join("file with spaces.txt"), contents)?;
    git(root, &["add", "."])?;
    git(root, &["commit", "--quiet", "-m", contents])?;
    git(root, &["rev-parse", "HEAD"])
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_discovery_is_read_only_and_review_freezes_exact_source() -> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_our_git", exercise).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_held_submission_updates_in_place_and_is_idempotent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_our_git_held_in_place", held_updates_in_place).await
}

async fn held_updates_in_place(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_OUR_GIT_MERGE_TOKEN",
    ]);
    unsafe {
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
    }
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
    let _base = commit(&repo, "original")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    let repository = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Held in place','held-in-place')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
    )
    .bind(project)
    .bind(org)
    .bind(actor)
    .execute(&pool)
    .await?;
    let git_role = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git contributor fixture',ARRAY['git_read','git_write','git_merge'])",
    )
    .bind(git_role)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(project)
    .bind(actor)
    .bind(git_role)
    .execute(&pool)
    .await?;
    let thread = working_thread(&pool, actor, org, project, "running").await?;
    let conversation: Uuid =
        sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    let generation: i64 = 1;
    let branch = format!("threads/{thread}");
    // Create conflicting thread branch and advance main on the same file.
    git(&repo, &["checkout", "-q", "-b", &branch])?;
    let held_head = commit(&repo, "thread conflicting edit")?;
    git(&repo, &["checkout", "-q", "main"])?;
    let _moved_main = commit(&repo, "main conflicting edit")?;
    git(&repo, &["checkout", "-q", &branch])?;
    let (remote, server, _requests) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    let key = repository.simple().to_string();
    sqlx::query(
        "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')",
    )
    .bind(repository)
    .bind(format!("source-{repository}"))
    .bind(org)
    .bind(actor)
    .bind(system_provider_library::connection_name(&key))
    .bind(system_provider_library::profile_name(&key))
    .bind(json!({"remote":remote}))
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)",
    )
    .bind(repository)
    .bind(project)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)",
    )
    .bind(thread)
    .bind(project)
    .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}]))
    .execute(&pool)
    .await?;
    let context = crate::intelligence::ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: Some(conversation),
        audience: vec![actor],
        project_id: Some(project),
        resource_id: Some(thread),
        policy_revision: 0,
        external_grant_id: None,
        capabilities: Vec::new(),
    };
    // 1. First submit against conflicting main -> held with merge.clean == false and conflicts.
    let first = changes::submit_thread_head(
        &state,
        &context,
        generation,
        thread,
        &json!({
            "headSha": held_head,
            "repositoryId": repository,
            "title": "Resolve conflict in place",
            "description": "First attempt"
        }),
    )
    .await?;
    assert_eq!(first["state"], "held", "{first}");
    assert_eq!(first["baseBranch"], "main", "{first}");
    assert_eq!(first["merge"]["clean"], false, "{first}");
    assert_eq!(
        first["merge"]["conflicts"],
        json!(["file with spaces.txt"]),
        "{first}"
    );
    let first_change_id = first["changeId"].as_str().unwrap().to_owned();

    // 2. Merge main into the thread branch, resolve the conflict, and resubmit.
    let merge_exit = fixture_git(&repo)
        .args(["merge", "--no-commit", "main"])
        .status()?;
    assert!(!merge_exit.success(), "expected merge conflict on main");
    std::fs::write(repo.join("file with spaces.txt"), "resolved combined edit")?;
    git(&repo, &["add", "."])?;
    git(
        &repo,
        &["commit", "--quiet", "-m", "Merge main and resolve"],
    )?;
    let resolved_head = git(&repo, &["rev-parse", "HEAD"])?;

    let second = changes::submit_thread_head(
        &state,
        &context,
        generation,
        thread,
        &json!({
            "headSha": resolved_head,
            "repositoryId": repository,
            "title": "Resolve conflict in place",
            "description": "Resolved conflict"
        }),
    )
    .await?;
    assert_eq!(second["state"], "pending", "{second}");
    assert_eq!(
        second["changeId"], first_change_id,
        "existing held submission must be updated in place, not orphaned"
    );
    assert_eq!(second["headSha"], resolved_head, "{second}");
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id,state,head_sha FROM source_submissions WHERE thread_id=$1 AND repository_id=$2",
    )
    .bind(thread)
    .bind(repository)
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        rows.len(),
        1,
        "must have exactly 1 submission row, no orphaned held row: {rows:?}"
    );
    assert_eq!(rows[0].1, "pending");
    assert_eq!(rows[0].2, resolved_head);

    // 3. Re-submitting the same resolved commit (with a different operationId) is an idempotent no-op.
    let retry = changes::submit_thread_head(
        &state,
        &context,
        generation,
        thread,
        &json!({
            "operationId": Uuid::new_v4(),
            "headSha": resolved_head,
            "repositoryId": repository,
            "title": "Resolve conflict in place"
        }),
    )
    .await?;
    assert_eq!(retry["changeId"], first_change_id, "{retry}");
    assert_eq!(retry["state"], "pending", "{retry}");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM source_submissions WHERE thread_id=$1 AND repository_id=$2",
    )
    .bind(thread)
    .bind(repository)
    .fetch_one(&pool)
    .await?;
    assert_eq!(count, 1, "idempotent resubmit must keep exactly 1 row");

    // 4. A correction pushed while the change waits for approval moves that same change to the
    // new head. The earlier code can no longer be approved, and nothing is approved for the new.
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(thread).bind(actor)
        .bind(json!({"deliveryOperationId": Uuid::new_v4()})).execute(&pool).await?;
    let corrected_head = commit(&repo, "one more correction")?;
    let corrected = changes::submit_thread_head(
        &state,
        &context,
        generation,
        thread,
        &json!({"headSha": corrected_head, "repositoryId": repository, "title": "One more line",
            "description": "The file has one more line."}),
    )
    .await?;
    // It still says what the whole change is, and then what the correction did.
    let words: (String, String) = sqlx::query_as(
        "SELECT file_stats->>'subject',description FROM source_submissions WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        words,
        (
            "Resolve conflict in place".to_owned(),
            "Resolved conflict\n\nUpdate: The file has one more line.".to_owned()
        )
    );
    let rows: Vec<(Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT id,state,head_sha,approved_by IS NOT NULL FROM source_submissions WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        rows,
        vec![(
            rows[0].0,
            "pending".to_owned(),
            corrected_head.clone(),
            false
        )],
        "a corrected change stays one change"
    );
    assert_eq!(corrected["changeId"], first_change_id, "{corrected}");
    let earlier = crate::source::submissions::approve_as(
        &state,
        actor,
        org,
        project,
        rows[0].0,
        crate::source::submissions::Approval {
            head_sha: resolved_head,
        },
    )
    .await;
    assert!(matches!(earlier, Err(AppError::Conflict(_))), "{earlier:?}");

    // 5. An approval given just before a correction arrives is for the earlier code, so it does
    // not stay. A merge worker that read that approval first records nothing.
    use crate::source::merge::{self, Inputs, Write};
    let change = rows[0].0;
    let approve = |id: Uuid, head_sha: String| {
        crate::source::submissions::approve_as(
            &state,
            actor,
            org,
            project,
            id,
            crate::source::submissions::Approval { head_sha },
        )
    };
    let submit = |head: String| {
        let (state, context) = (&state, &context);
        async move {
            changes::submit_thread_head(
                state,
                context,
                generation,
                thread,
                &json!({"headSha": head, "repositoryId": repository}),
            )
            .await
        }
    };
    let stored = || {
        sqlx::query_as::<_, (Uuid, String, String, bool)>(
            "SELECT id,state,head_sha,approved_by IS NOT NULL FROM source_submissions WHERE thread_id=$1 ORDER BY created_at",
        )
        .bind(thread)
        .fetch_all(&pool)
    };
    approve(change, corrected_head.clone()).await?;
    // Slack previews of the change and of its thread, which still say "approved".
    let install = Uuid::new_v4();
    sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3)")
        .bind(install).bind(org).bind(project).execute(&pool).await?;
    for (kind, id) in [("change", change), ("thread", thread)] {
        sqlx::query("WITH u AS (INSERT INTO chat_unfurls(install_id,org_id,channel_id,message_ts,sharer_actor_id,channel_kind,links,card_hash,expires_at) VALUES($1,$2,'C1',$3,$4,'private','[]','h',now()+interval '1 day') RETURNING id) INSERT INTO chat_unfurl_targets(unfurl_id,kind,entity_id) SELECT id,$3,$5 FROM u")
            .bind(install).bind(org).bind(kind).bind(actor).bind(id).execute(&pool).await?;
    }
    let later_head = commit(&repo, "a correction while the approval waits")?;
    submit(later_head.clone()).await?;
    let waiting = vec![(change, "pending".to_owned(), later_head.clone(), false)];
    assert_eq!(stored().await?, waiting, "the approval does not carry over");
    // The thread says so once, to the approver, and only for the update that dropped an approval.
    submit(later_head.clone()).await?;
    let told = || {
        sqlx::query_as::<_, (String, serde_json::Value, Vec<Uuid>)>(
            "SELECT data->>'headSha',data->'approvalDropped',addressed FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='updated' ORDER BY created_at",
        )
        .bind(thread)
        .fetch_all(&pool)
    };
    let dropped = |head: &str| (head.to_owned(), json!(true), vec![actor]);
    assert_eq!(told().await?, [dropped(&later_head)]);
    let stale: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_unfurls WHERE dirty_at IS NULL")
        .fetch_one(&pool)
        .await?;
    assert_eq!(stale, 0, "both previews are read again");
    let inputs = Inputs {
        head: corrected_head,
        merge: None,
    };
    merge::apply(&state, change, &inputs, Write::Keep("stale".into())).await?;
    assert_eq!(
        stored().await?,
        waiting,
        "the earlier approval merges nothing"
    );

    // Of two submissions at once, the one that read the thread first is the slower one here: the
    // change has already moved to a head its checkout does not hold, and does not move back.
    let moved = "f".repeat(40);
    let head_is = |head: String| {
        sqlx::query("UPDATE source_submissions SET head_sha=$2 WHERE id=$1")
            .bind(change)
            .bind(head)
    };
    head_is(moved.clone()).execute(&pool).await?;
    let slower = submit(later_head.clone()).await;
    assert!(
        matches!(&slower, Err(AppError::ConflictWithRecovery { recovery, .. }) if recovery.contains(&moved)),
        "{slower:?}"
    );
    assert_eq!(
        stored().await?,
        vec![(change, "pending".to_owned(), moved, false)]
    );
    head_is(later_head.clone()).execute(&pool).await?;

    // 6. Once its merge commit is made, the approved code merges as it is. A correction that
    // arrives then is a change of its own, and waits for its own approval.
    approve(change, later_head.clone()).await?;
    merge::reconcile(&state).await?;
    let last_head = commit(&repo, "a correction while the change merges")?;
    let last = submit(last_head.clone()).await?;
    assert_ne!(last["changeId"], first_change_id, "{last}");
    merge::reconcile(&state).await?;
    let settled = stored().await?;
    assert_eq!(settled.len(), 2, "{settled:?}");
    assert_eq!(
        settled[0],
        (change, "merged".to_owned(), later_head.clone(), true)
    );
    assert_eq!(
        (settled[1].1.as_str(), &settled[1].2, settled[1].3),
        ("pending", &last_head, false)
    );

    // 7. A correction that conflicts with the base drops the approval too, and is held.
    let last = settled[1].0;
    approve(last, last_head).await?;
    git(&repo, &["checkout", "-q", "main"])?;
    commit(&repo, "main conflicts once more")?;
    git(&repo, &["checkout", "-q", &branch])?;
    let conflicting = commit(&repo, "a correction that conflicts")?;
    let held = submit(conflicting.clone()).await?;
    assert_eq!(held["state"], "held", "{held}");
    assert_eq!(told().await?, [dropped(&later_head), dropped(&conflicting)]);

    // The same commit again in other words has nothing new to tell.
    let text = || {
        sqlx::query_scalar::<_, String>("SELECT description FROM source_submissions WHERE id=$1")
            .bind(last)
            .fetch_one(&pool)
    };
    sqlx::query("UPDATE source_submissions SET description='All of it.' WHERE id=$1")
        .bind(last)
        .execute(&pool)
        .await?;
    changes::submit_thread_head(
        &state,
        &context,
        generation,
        thread,
        &json!({"operationId": Uuid::new_v4(), "headSha": conflicting, "repositoryId": repository,
            "description": "The same correction in other words."}),
    )
    .await?;
    assert_eq!(text().await?, "All of it.");

    // 8. The approval of a head the delivery has pushed past holds the change. Studio then moves
    // the change to the newer head itself, which drops that approval.
    let merging = fixture_git(&repo)
        .args(["merge", "--no-commit", "main"])
        .status()?;
    assert!(!merging.success(), "expected a merge conflict on main");
    let resolved = commit(&repo, "resolved once more")?;
    // A merge that was tried before the hold leaves its commit on the change. The resolved
    // change still says what all of it is.
    sqlx::query("UPDATE source_submissions SET merge_sha='tried',description='All of it.',file_stats=COALESCE(file_stats,'{}')||'{\"subject\":\"The whole change\",\"subjectFrom\":\"raiser\"}' WHERE id=$1")
        .bind(last).execute(&pool).await?;
    changes::submit_thread_head(
        &state,
        &context,
        generation,
        thread,
        &json!({"headSha": resolved, "repositoryId": repository, "title": "Resolve the conflict",
            "description": "Both sides are kept."}),
    )
    .await?;
    let words: (String, String) = sqlx::query_as(
        "SELECT file_stats->>'subject',description FROM source_submissions WHERE id=$1",
    )
    .bind(last)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        words,
        (
            "The whole change".to_owned(),
            "All of it.\n\nUpdate: Both sides are kept.".to_owned()
        )
    );
    approve(last, resolved.clone()).await?;
    let unsent = commit(&repo, "a correction not submitted yet")?;
    merge::reconcile(&state).await?;
    assert_eq!(
        stored().await?[1],
        (last, "held".to_owned(), resolved, true)
    );
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    reconcile::pass(&state).await?;
    assert_eq!(
        stored().await?[1],
        (last, "pending".to_owned(), unsent.clone(), false)
    );
    assert_eq!(
        told().await?,
        [
            dropped(&later_head),
            dropped(&conflicting),
            dropped(&unsent)
        ]
    );
    // Nobody described that newer commit, so the text says that there is more.
    let more = "Updated again. The thread says what changed.";
    assert_eq!(
        text().await?,
        format!("All of it.\n\nUpdate: Both sides are kept.\n\n{more}")
    );

    // 9. Of two corrections at once, neither loses its words.
    sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let second = commit(&repo, "two corrections at once")?;
    let mut first = pool.begin().await?;
    sqlx::query(
        "UPDATE source_submissions SET description='All of it.\n\nUpdate: The first.' WHERE id=$1",
    )
    .bind(last)
    .execute(&mut *first)
    .await?;
    let args = json!({"headSha": second, "repositoryId": repository, "description": "The second."});
    tokio::try_join!(
        async {
            changes::submit_thread_head(&state, &context, generation, thread, &args).await?;
            Ok(())
        },
        async {
            while !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')")
                .fetch_one(&pool)
                .await?
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            first.commit().await?;
            Ok::<_, anyhow::Error>(())
        }
    )?;
    assert_eq!(
        text().await?,
        "All of it.\n\nUpdate: The first.\n\nUpdate: The second."
    );

    server.abort();
    Ok(())
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_OUR_GIT_MERGE_TOKEN",
    ]);
    unsafe {
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
    }
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
    let base = commit(&repo, "original")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let repository = Uuid::new_v4();
    let branch = format!("threads/{thread}");
    git(&repo, &["checkout", "-q", "-b", &branch])?;
    let head = commit(&repo, "first change")?;
    let (remote, server, network_requests) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Source changes','source-changes')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let git_role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git contributor fixture',ARRAY['git_read','git_write','git_merge'])")
        .bind(git_role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(git_role).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)").bind(thread).bind(org).bind(project).bind(actor).bind(json!({"title":"Fix login"})).execute(&pool).await?;
    let key = repository.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
        .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
    // Listing twenty changed threads uses metadata and transfers no Git objects.
    let mut other_branches = Vec::new();
    for index in 0..19 {
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)")
            .bind(other).bind(org).bind(project).bind(actor).bind(json!({"title":format!("Other {index}")})).execute(&pool).await?;
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
            .bind(other).bind(project).bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
        let other_branch = format!("threads/{other}");
        git(&repo, &["checkout", "-q", "-b", &other_branch, "main"])?;
        commit(&repo, &format!("other change {index}"))?;
        git(&repo, &["checkout", "-q", &branch])?;
        other_branches.push(other_branch);
    }
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let discovered = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert_eq!(
        network_requests.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "discovery reads metadata without transferring Git objects"
    );
    let discovered = discovered["changes"].as_array().unwrap();
    assert_eq!(discovered.len(), 20);
    let original = discovered
        .iter()
        .find(|change| change["id"] == format!("thread:{thread}:{repository}"))
        .unwrap();
    assert_eq!(original["title"], "Fix login");
    assert_eq!(original["state"], "available");
    // Its commits were never raised as a change. Once asked, Git's answer is kept and read with
    // no Git call (`our_git_heads.rs`): the Threads list shows that thread as Done with a warning.
    let binding: crate::source::RepositoryBinding = serde_json::from_value(
        json!({"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}),
    )?;
    let threads = [thread];
    let unraised = || changes::unraised(&pool, &threads);
    assert!(
        unraised().await.is_empty(),
        "nothing is kept before Git is asked"
    );
    changes::keep_branch_head(&state, &binding, &[thread]).await?;
    assert!(unraised().await.contains_key(&thread));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM source_submissions")
            .fetch_one(&pool)
            .await?,
        0
    );
    for other_branch in other_branches {
        git(&repo, &["branch", "-D", &other_branch])?;
    }
    // Branches deleted behind Studio's back: a push through Studio would have moved this.
    studio_identity::auth::bump_our_git_refs(&pool, "fixture/repo").await;
    let missing = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert_eq!(missing["changes"].as_array().unwrap().len(), 1);
    assert!(missing["errors"].as_array().unwrap().is_empty());
    let operation = Uuid::new_v4();
    let id = format!("thread:{thread}");
    let review = || changes::ReviewInput {
        operation_id: operation,
        head_sha: head.clone(),
        title: Some("  Fix login for good ".into()),
        description: Some("Login keeps the session.\nChecked by hand.".into()),
    };
    let frozen = changes::review(
        State(state.clone()),
        user,
        Path((org, project, id.clone())),
        Json(review()),
    )
    .await?
    .0;
    assert_eq!(frozen.id, format!("submission:{operation}"));
    // The member's own words name the change and describe it.
    assert_eq!(frozen.title, "Fix login for good");
    assert_eq!(
        frozen.description.as_deref(),
        Some("Login keeps the session.\nChecked by hand.")
    );
    assert_eq!(frozen.base_sha, Some(base.clone()));
    assert!(frozen.diff.as_ref().unwrap().contains("first change"));
    assert_eq!(
        frozen.files.as_ref().unwrap()[0]["path"],
        "file with spaces.txt"
    );
    let _ = changes::review(
        State(state.clone()),
        user,
        Path((org, project, id)),
        Json(review()),
    )
    .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM source_submissions")
            .fetch_one(&pool)
            .await?,
        1
    );
    // A submission at the branch's head, whatever its state, means someone decided.
    assert!(unraised().await.is_empty());
    // The submission keeps its counts as it is recorded, so its first status read downloads
    // nothing.
    assert_eq!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT file_stats->>'head' FROM source_submissions WHERE id=$1"
        )
        .bind(operation)
        .fetch_one(&pool)
        .await?,
        Some(head.clone())
    );
    // Two repositories can have exactly the same branch and head commit. Each
    // review still uses its own repository and operation identity.
    let sibling = tempfile::tempdir()?;
    let second_repo = sibling.path().join("repo");
    git(
        sibling.path(),
        &[
            "clone",
            "--mirror",
            repo.to_str().unwrap(),
            second_repo.to_str().unwrap(),
        ],
    )?;
    let (second_remote, second_server, second_requests) =
        http_fixture(sibling.path().to_path_buf(), second_repo, "other").await?;
    let second = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
        .bind(second).bind(format!("source-{second}")).bind(org).bind(actor)
        .bind(json!({"remote":second_remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/other','main',true)")
        .bind(second).bind(project).execute(&pool).await?;
    sqlx::query("UPDATE thread_source_bindings SET repositories=repositories || $2,checkout_paths=$3 WHERE thread_id=$1")
        .bind(thread)
        .bind(json!([{"provider":"our_git","repositoryId":second,"fullName":"fixture/other","defaultBranch":"main","remote":second_remote}]))
        .bind(json!({second.to_string():"other"})).execute(&pool).await?;
    let changes = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    let ids = changes["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|change| change["id"].as_str())
        .collect::<Vec<_>>();
    let second_id = format!("thread:{thread}:{second}");
    assert!(ids.contains(&frozen.id.as_str()));
    assert!(ids.contains(&second_id.as_str()));
    // While the thread still works, a repository with nothing submitted is mid-turn and
    // Git isn't read for it; the repository with a submission is still listed.
    let (grant, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Fix login','Fix login')")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'fixture','Gate',now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(org).bind(project).bind(thread).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'gate-conversation')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'gate-start',repeat('a',64),'running')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&pool).await?;
    let working = changes::thread_changes(&state, actor, org, project, thread, &[])
        .await?
        .0?;
    assert_eq!(
        working
            .iter()
            .map(|change| change.summary["repositoryId"].clone())
            .collect::<Vec<_>>(),
        vec![json!(repository.to_string())],
        "a running thread shows only the repository it submitted"
    );
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let finished = changes::thread_changes(&state, actor, org, project, thread, &[])
        .await?
        .0?;
    assert_eq!(
        finished.len(),
        2,
        "a finished thread shows every repository's change"
    );
    // The status keeps a submission's counts on its row, for the commits they were counted
    // between, and the next poll reads them there instead of downloading the branch again.
    let kept: serde_json::Value =
        sqlx::query_scalar("SELECT file_stats FROM source_submissions WHERE id=$1")
            .bind(operation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(kept["head"], json!(frozen.head_sha));
    assert_eq!(kept["files"][0]["path"], "file with spaces.txt");
    sqlx::query("UPDATE source_submissions SET file_stats=jsonb_set(file_stats,'{files,0,path}','\"kept.txt\"') WHERE id=$1")
        .bind(operation).execute(&pool).await?;
    let status_of = |changes: Vec<changes::ThreadChange>| {
        changes
            .into_iter()
            .find(|change| change.summary["repositoryId"] == json!(repository.to_string()))
            .expect("the submitted repository's change")
            .summary
    };
    let polled = status_of(
        changes::thread_changes(&state, actor, org, project, thread, &[])
            .await?
            .0?,
    );
    assert_eq!(
        polled["files"][0]["path"], "kept.txt",
        "a poll reads the kept counts"
    );
    // A poll after both branches were counted asks each repository's API for its heads, and
    // makes no Git request at all.
    let requests = || {
        (
            network_requests.load(std::sync::atomic::Ordering::SeqCst),
            second_requests.load(std::sync::atomic::Ordering::SeqCst),
        )
    };
    let before = requests();
    changes::thread_changes(&state, actor, org, project, thread, &[])
        .await?
        .0?;
    let after = requests();
    assert_eq!(
        (after.0 - before.0, after.1 - before.1),
        (0, 0),
        "a repeated poll reads heads only"
    );
    // A merged submission whose thread branch has not moved stands for the thread, with the
    // same kept counts.
    sqlx::query("UPDATE source_submissions SET state='merged' WHERE id=$1")
        .bind(operation)
        .execute(&pool)
        .await?;
    let merged = status_of(
        changes::thread_changes(&state, actor, org, project, thread, &[])
            .await?
            .0?,
    );
    assert_eq!(
        (merged["state"].clone(), merged["files"][0]["path"].clone()),
        (json!("merged"), json!("kept.txt"))
    );
    // Counts kept for other commits are not this row's: they are counted again.
    sqlx::query("UPDATE source_submissions SET state='pending',file_stats=jsonb_set(file_stats,'{head}','\"other\"') WHERE id=$1")
        .bind(operation).execute(&pool).await?;
    let recounted = status_of(
        changes::thread_changes(&state, actor, org, project, thread, &[])
            .await?
            .0?,
    );
    assert_eq!(recounted["files"][0]["path"], "file with spaces.txt");
    let first = changes::detail(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{thread}"))),
    )
    .await?
    .0;
    assert_eq!(first.repository_id, repository.to_string());
    // Opening a live thread change again reads its heads and kept patch: no Git transfer.
    let transfers = network_requests.load(std::sync::atomic::Ordering::SeqCst);
    let reopened = changes::detail(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{thread}"))),
    )
    .await?
    .0;
    assert_eq!(
        network_requests.load(std::sync::atomic::Ordering::SeqCst),
        transfers
    );
    assert_eq!(
        (&reopened.diff, &reopened.files),
        (&first.diff, &first.files)
    );
    assert_eq!(reopened.state, first.state);
    assert!(matches!(
        changes::review(
            State(state.clone()),
            user,
            Path((org, project, second_id.clone())),
            Json(review()),
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let second_review = changes::review(
        State(state.clone()),
        user,
        Path((org, project, second_id)),
        Json(changes::ReviewInput {
            operation_id: Uuid::new_v4(),
            head_sha: head.clone(),
            title: None,
            description: None,
        }),
    )
    .await?
    .0;
    assert_eq!(second_review.repository_id, second.to_string());
    assert_eq!(second_review.head_sha, frozen.head_sha);
    second_server.abort();

    let next = commit(&repo, "second change")?;
    let stale = changes::detail(
        State(state.clone()),
        user,
        Path((org, project, frozen.id.clone())),
    )
    .await?
    .0;
    assert_eq!(stale.head_sha, head);
    assert!(!stale.can_approve);
    assert_eq!(
        stale.latest_change_id,
        Some(format!("thread:{thread}:{repository}"))
    );
    let latest = changes::detail(
        State(state.clone()),
        user,
        Path((org, project, stale.latest_change_id.clone().unwrap())),
    )
    .await?
    .0;
    assert_eq!(latest.head_sha, next);
    assert!(latest.can_review);
    assert!(!stale.diff.unwrap().contains("second change"));
    assert!(matches!(
        changes::approve(
            State(state.clone()),
            user,
            Path((org, project, frozen.id)),
            Json(changes::ApprovalInput {
                operation_id: Uuid::new_v4(),
                head_sha: head,
                base_sha: None,
                merge_method: None
            })
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    git(&repo, &["checkout", "-q", "main"])?;
    git(&repo, &["merge", "--ff-only", &branch])?;
    assert_eq!(git(&repo, &["rev-parse", "main"])?, next);
    let merged = super::thread(&state, org, project, thread, Some(repository), false).await?;
    assert_eq!(merged.state, "merged");
    assert!(!merged.can_review);
    let accepted = Uuid::new_v4();
    let tree = git(&repo, &["rev-parse", &format!("{base}^{{tree}}")])?;
    sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,'our_git',$3,'refs/heads/main',$4,$5,'our_git:import:fixture',now())")
        .bind(accepted).bind(project).bind(repository.to_string()).bind(&base).bind(tree).execute(&pool).await?;
    let count_requests =
        || Ok::<usize, anyhow::Error>(network_requests.load(std::sync::atomic::Ordering::SeqCst));
    let requests_before = count_requests()?;
    let history = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(changes::ChangeListQuery { recorded: true }),
    )
    .await?
    .0;
    assert_eq!(count_requests()?, requests_before);
    assert!(
        history["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["id"] == format!("revision:{accepted}")
                && change["canReview"] == false)
    );
    let imported = changes::detail(
        State(state.clone()),
        user,
        Path((org, project, format!("revision:{accepted}"))),
    )
    .await?
    .0;
    assert_eq!(imported.head_sha, base);
    assert_eq!(imported.title, "original");
    assert!(!imported.can_approve);
    // Grok Run, 14 November 2026: Studio merges a thread's last unmerged change while the
    // thread still runs its checks. The merge ends that work as a stop does.
    git(&repo, &["checkout", "-q", &branch])?;
    let third = commit(&repo, "third change")?;
    let third_tree = git(&repo, &["rev-parse", &format!("{third}^{{tree}}")])?;
    sqlx::query(
        "UPDATE team_work SET state='running',progress='Running its checks' WHERE thread_id=$1",
    )
    .bind(thread)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-merge')")
        .bind(thread).bind(thread.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'tm-merge','http://127.0.0.1:1/')")
        .bind(Uuid::new_v4()).bind(thread).bind(thread.to_string()).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'Fix the login button')",
    )
    .bind(Uuid::new_v4())
    .bind(thread)
    .execute(&pool)
    .await?;
    // The other repository's change merged earlier.
    sqlx::query("UPDATE source_submissions SET state='merged' WHERE repository_id=$1")
        .bind(second)
        .execute(&pool)
        .await?;
    let approved = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,approved_by,approved_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,'approved',$8,now())")
        .bind(approved).bind(project).bind(thread).bind(repository).bind(&next).bind(&third).bind(&third_tree).bind(actor).execute(&pool).await?;
    // The first pass fixes the merge commit; the work goes on until the merge lands.
    crate::source::merge::reconcile(&state).await?;
    assert_eq!(work_of(&pool, actor, thread).await?["state"], "running");
    crate::source::merge::reconcile(&state).await?;
    let landed: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(approved)
        .fetch_one(&pool)
        .await?;
    assert_eq!(landed, "merged");
    let ended = json!({
        "state":"stopped",
        "progress":"Its change was merged, so its work ended. Last progress: Running its checks",
        "delivery":"withdrawn/change_merged",
        "binding":"revoked/stopped",
        "attention":{"stage":"Merged","state":"Done","waitingFor":null,"progressBeforeMerge":false},
    });
    assert_eq!(work_of(&pool, actor, thread).await?, ended);
    // Nothing is left to merge, and the ended work stays as it is.
    crate::source::merge::reconcile(&state).await?;
    assert_eq!(work_of(&pool, actor, thread).await?, ended);
    assert!(matches!(
        changes::detail(
            State(state),
            user,
            Path((org, Uuid::new_v4(), format!("thread:{thread}")))
        )
        .await,
        Err(AppError::NotFound)
    ));
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_an_our_git_merge_ends_only_its_own_threads_work() -> anyhow::Result<()> {
    studio_db::test_util::isolated("our_git_merge_own_thread", merge_own_thread).await
}

/// A recorded merge ends only the work of the thread whose submission it merged. Thread B's
/// earlier change merged and B works on a follow-up: a merge of thread A's change leaves B
/// as it was, with nothing for the events sweep to read.
async fn merge_own_thread(pool: sqlx::PgPool) -> anyhow::Result<()> {
    unsafe {
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
    }
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
    let base = commit(&repo, "original")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, repository) = (Uuid::new_v4(), Uuid::new_v4());
    let (remote, server, git_requests) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Own merge','own-merge')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let git_role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git contributor fixture',ARRAY['git_read','git_write','git_merge'])")
        .bind(git_role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(git_role).execute(&pool).await?;
    let key = repository.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
    let own = working_thread(&pool, actor, org, project, "running").await?;
    let follow_up = working_thread(&pool, actor, org, project, "running").await?;
    for thread in [own, follow_up] {
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
            .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
    }
    // B's first change merged earlier; B now works on a follow-up.
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,approved_by,approved_at,merge_sha) VALUES($1,$2,$3,$4,'a','b','c',$5,'merged',$5,now(),'d')")
        .bind(Uuid::new_v4()).bind(project).bind(follow_up).bind(repository).bind(actor).execute(&pool).await?;
    let (untouched, at) = (
        work_of(&pool, actor, follow_up).await?,
        changed_at(&pool, follow_up).await?,
    );
    git(&repo, &["checkout", "-q", "-b", &format!("threads/{own}")])?;
    let head = commit(&repo, "own change")?;
    let tree = git(&repo, &["rev-parse", &format!("{head}^{{tree}}")])?;
    let submitted = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,approved_by,approved_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,'approved',$8,now())")
        .bind(submitted).bind(project).bind(own).bind(repository).bind(&base).bind(&head).bind(&tree).bind(actor).execute(&pool).await?;
    crate::source::merge::reconcile(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    assert_eq!(work_of(&pool, actor, own).await?["state"], "stopped");
    assert_eq!(work_of(&pool, actor, follow_up).await?, untouched);
    assert_eq!(changed_at(&pool, follow_up).await?, at);
    // A merged change's review is its kept patch: once read, it never downloads again, even
    // after its branch is rewritten.
    let first = super::submission(&state, org, project, submitted, true).await?;
    assert_eq!(first.state, "merged");
    assert!(
        first
            .diff
            .as_deref()
            .is_some_and(|d| d.contains("own change"))
    );
    // The merged thread's own change has nothing left to show: however often main moves on
    // and it is opened again, it keeps no rows and downloads nothing.
    let rows = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM source_change_patches").fetch_one(&pool)
    };
    let (kept, transfers) = (
        rows().await?,
        git_requests.load(std::sync::atomic::Ordering::SeqCst),
    );
    git(&repo, &["checkout", "-q", "main"])?;
    for n in 0..3 {
        write(&repo, &format!("later-{n}.md"), "later")?;
        let change = super::thread(&state, org, project, own, Some(repository), true).await?;
        assert_eq!(change.state, "merged");
        assert_eq!(change.files, Some(Vec::new()));
        assert_eq!(change.diff.as_deref(), Some(""));
    }
    assert_eq!(rows().await?, kept, "main moving on adds no rows");
    assert_eq!(
        git_requests.load(std::sync::atomic::Ordering::SeqCst),
        transfers
    );
    git(&repo, &["checkout", "-q", "--detach"])?;
    git(&repo, &["branch", "-f", &format!("threads/{own}"), &base])?;
    let transfers = git_requests.load(std::sync::atomic::Ordering::SeqCst);
    let again = super::submission(&state, org, project, submitted, true).await?;
    assert_eq!(
        git_requests.load(std::sync::atomic::Ordering::SeqCst),
        transfers,
        "a merged review downloads nothing"
    );
    assert_eq!((&again.diff, &again.files), (&first.diff, &first.files));
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_thread_change_is_its_own_diff_stays_current_and_can_be_rejected()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_our_git_reconcile", reconcile_and_reject).await
}

fn write(root: &FsPath, path: &str, contents: &str) -> anyhow::Result<String> {
    std::fs::write(root.join(path), contents)?;
    git(root, &["add", "."])?;
    git(
        root,
        &["commit", "--quiet", "-m", &format!("{path}: {contents}")],
    )?;
    git(root, &["rev-parse", "HEAD"])
}

async fn reconcile_and_reject(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_OUR_GIT_MERGE_TOKEN",
    ]);
    unsafe {
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
    }
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
    write(&repo, "README.md", "readme")?;
    write(&repo, "owner.rs", "owner")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, repository) = (Uuid::new_v4(), Uuid::new_v4());
    let (remote, server, git_requests) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    let git_transfers = || git_requests.load(std::sync::atomic::Ordering::SeqCst);
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Source changes','source-changes')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let git_role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git contributor fixture',ARRAY['git_read','git_write','git_merge'])")
        .bind(git_role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(git_role).execute(&pool).await?;
    let key = repository.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
    let thread_on = |title: &'static str| {
        let pool = pool.clone();
        let remote = remote.clone();
        async move {
            let thread = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)")
                .bind(thread).bind(org).bind(project).bind(actor).bind(json!({"title":title})).execute(&pool).await?;
            sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
                .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
            Ok::<_, anyhow::Error>(thread)
        }
    };
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let detail = |id: String| changes::detail(State(state.clone()), user, Path((org, project, id)));

    // A thread starts from main and changes the README; main then moves underneath it.
    let thread = thread_on("Clarify the README").await?;
    let branch = format!("threads/{thread}");
    git(&repo, &["checkout", "-q", "-b", &branch, "main"])?;
    let change = write(&repo, "README.md", "clarified")?;
    let conflicting = thread_on("Rewrite the owner").await?;
    git(
        &repo,
        &[
            "checkout",
            "-q",
            "-b",
            &format!("threads/{conflicting}"),
            "main",
        ],
    )?;
    write(&repo, "owner.rs", "thread owner")?;
    // A finished thread whose change someone accepts after main conflicts with it.
    let finished = thread_on("Rename the owner").await?;
    let finished_branch = format!("threads/{finished}");
    git(&repo, &["checkout", "-q", "-b", &finished_branch, "main"])?;
    let renamed = write(&repo, "owner.rs", "renamed owner")?;
    git(&repo, &["checkout", "-q", "main"])?;
    let moved = write(&repo, "owner.rs", "stopped in error first")?;

    // While the thread's turn still runs its branch is its own: the change stays held and
    // says when Studio brings it up to date.
    let (grant, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Clarify the README','Clarify the README')")
        .bind(thread).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'fixture','Reader',now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(org).bind(project).bind(thread).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'reader-conversation')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'reader-start',repeat('a',64),'running')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&pool).await?;
    let deep = deep_fetches();
    let held = detail(format!("thread:{thread}")).await?.0;
    assert_eq!(
        deep_fetches(),
        deep,
        "a held thread is read from its base, head and merge base"
    );
    assert_eq!(held.state, "held");
    assert_eq!(held.head_sha, change);
    assert_eq!(held.held_reason.as_deref(), Some("working"));
    assert!(
        held.blockers[0].contains("when its current turn ends"),
        "{:?}",
        held.blockers
    );
    let files: Vec<_> = held
        .files
        .as_ref()
        .unwrap()
        .iter()
        .map(|file| file["path"].clone())
        .collect();
    assert_eq!(
        files,
        vec![json!("README.md")],
        "only the thread's own change is listed"
    );
    assert!(
        !held.diff.as_ref().unwrap().contains("owner"),
        "main's newer commits are not shown as removals"
    );
    assert!(held.can_reject);
    assert!(held.can_review, "a change main moved past can be accepted");
    // A held change is read from Git each time, since its read may bring the thread up to
    // date, so its patch is not kept.
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM source_change_patches WHERE head_sha=$1 AND base_sha=$2",
    )
    .bind(&change)
    .bind(held.base_sha.as_deref())
    .fetch_one(&pool)
    .await?;
    assert_eq!(kept, 0, "a held change keeps no patch");
    // Accepting a thread that main moved past is not refused: the acceptance is recorded,
    // and the change stays held until Studio has brought the thread up to date.
    let operation = Uuid::new_v4();
    let early = changes::review(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{thread}"))),
        Json(changes::ReviewInput {
            operation_id: operation,
            head_sha: change.clone(),
            title: None,
            description: None,
        }),
    )
    .await?
    .0;
    assert_eq!(
        (early.id.as_str(), early.state.as_str()),
        (format!("submission:{operation}").as_str(), "held")
    );
    assert_eq!(early.held_reason.as_deref(), Some("working"));
    assert!(!early.can_approve && !early.can_review);
    assert_eq!(git(&repo, &["rev-parse", &branch])?, change);
    sqlx::query("UPDATE source_submissions SET description='Clearer.' WHERE id=$1")
        .bind(operation)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;

    // Once the thread settles, reading its held change merges main into the thread branch
    // with a deterministic commit: the reader does not wait for the Source worker's pass.
    let listed = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert!(
        listed["errors"].as_array().unwrap().is_empty(),
        "a held thread lists without errors"
    );
    let settled: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT updated_at FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    let deep = deep_fetches();
    let read = detail(format!("thread:{thread}")).await?.0;
    assert_eq!(
        deep_fetches(),
        deep,
        "the read brings the thread up to date from its three commits"
    );
    assert_eq!(read.state, "available");
    let announced: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT updated_at FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    assert!(
        announced > settled,
        "the thread is marked changed so its subscribers hear the change is ready"
    );
    assert!(read.blockers.is_empty() && read.held_reason.is_none());
    let current = git(&repo, &["rev-parse", &branch])?;
    assert_eq!(read.head_sha, current);
    assert_ne!(current, change);
    super::reconcile::pass(&state).await?;
    assert_eq!(
        git(&repo, &["rev-parse", &branch])?,
        current,
        "the worker's pass finds nothing left to do"
    );
    // Studio only merged main, so the text of the change stays as it is.
    let merged: (String, String) =
        sqlx::query_as("SELECT head_sha,description FROM source_submissions WHERE id=$1")
            .bind(operation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(merged, (current.clone(), "Clearer.".to_owned()));
    assert_eq!(git(&repo, &["rev-parse", &format!("{current}^1")])?, change);
    assert_eq!(git(&repo, &["rev-parse", &format!("{current}^2")])?, moved);
    let checkout = Checkout::fetch(&remote, "main", &branch).await?;
    let clean = super::reconcile::Merge::Clean {
        commit: current.clone(),
        tree: git(&repo, &["rev-parse", &format!("{current}^{{tree}}")])?,
    };
    assert_eq!(
        super::reconcile::merge(&checkout, "main", thread, (&moved, &change), None).await?,
        clean,
        "the same inputs give the same commit"
    );
    drop(checkout);
    // Only the three commits, without history or file contents, give that same commit when
    // their merge base is known.
    let merge_base = git(&repo, &["merge-base", &moved, &change])?;
    let commits = Checkout::fetch_commits(&remote, &[&moved, &change, &merge_base]).await?;
    assert_eq!(
        super::reconcile::merge(
            &commits,
            "main",
            thread,
            (&moved, &change),
            Some(&merge_base)
        )
        .await?,
        clean
    );
    drop(commits);
    let available = detail(format!("thread:{thread}")).await?.0;
    assert_eq!(available.state, "available");
    let files: Vec<_> = available
        .files
        .as_ref()
        .unwrap()
        .iter()
        .map(|file| file["path"].clone())
        .collect();
    assert_eq!(files, vec![json!("README.md")]);

    // A real conflict stays held, saying where and what to do next. No delivery agent
    // works on this thread, so accepting its change could not move it on.
    let deep = deep_fetches();
    let conflict = detail(format!("thread:{conflicting}")).await?.0;
    assert_eq!(
        deep_fetches(),
        deep,
        "a conflict is found from three commits"
    );
    assert_eq!(conflict.state, "held");
    assert_eq!(conflict.held_reason.as_deref(), Some("conflict"));
    assert!(
        conflict.blockers[0].contains("conflicts with the current main in owner.rs")
            && conflict.blockers[0].contains("No delivery sandbox is working on this thread"),
        "{:?}",
        conflict.blockers
    );
    assert!(!conflict.can_review);
    assert_eq!(
        git(&repo, &["rev-parse", &format!("threads/{conflicting}^")])?,
        git(&repo, &["rev-parse", "main^"])?
    );

    // The early acceptance followed Studio's merge: it waits for approval at the merged
    // head. When main moves again, the pending submission is frozen again at the new base,
    // head and tree.
    let accepted = detail(early.id.clone()).await?.0;
    assert_eq!(
        (accepted.state.as_str(), accepted.head_sha.as_str()),
        ("pending", current.as_str())
    );
    assert!(accepted.can_approve && accepted.blockers.is_empty());
    // A retry of that acceptance still names the head it submitted, and is the same one.
    let retried = changes::review(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{thread}"))),
        Json(changes::ReviewInput {
            operation_id: operation,
            head_sha: change.clone(),
            title: None,
            description: None,
        }),
    )
    .await?
    .0;
    assert_eq!(
        (retried.id.as_str(), retried.state.as_str()),
        (accepted.id.as_str(), "pending")
    );

    let reject = |id: String, operation: Uuid, head: &str| {
        changes::reject(
            State(state.clone()),
            user,
            Path((org, project, id)),
            Json(super::super::rejection::RejectInput {
                operation_id: operation,
                head_sha: head.to_owned(),
            }),
        )
    };
    // Rejecting a thread's change is audited and changes nobody's access.
    let dropped = thread_on("Drop the notes").await?;
    let dropped_branch = format!("threads/{dropped}");
    git(&repo, &["checkout", "-q", "-b", &dropped_branch, "main"])?;
    let dropped_head = write(&repo, "DROPPED.md", "dropped")?;
    git(&repo, &["checkout", "-q", "main"])?;
    let rules = access_rules(&pool, org).await?;
    let rejected = reject(format!("thread:{dropped}"), Uuid::new_v4(), &dropped_head).await?;
    assert_eq!(rejected.0.state, "rejected");
    assert_eq!(access_rules(&pool, org).await?, rules);
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE org_id=$1 AND action='source.reject' AND data->>'threadId'=$2")
        .bind(org).bind(dropped.to_string()).fetch_one(&pool).await?;
    assert_eq!(audited, 1);
    // The passes below follow the other threads only.
    git(&repo, &["branch", "-q", "-D", &dropped_branch])?;

    finished_thread_resolves_its_conflict(
        &Fixture {
            state: &state,
            pool: &pool,
            repo: &repo,
            user,
            org,
            project,
        },
        finished,
        &renamed,
    )
    .await?;
    // A thread nobody submitted, which the pass keeps current from here on.
    let tidy = thread_on("Tidy the notes").await?;
    let on = git(&repo, &["symbolic-ref", "--short", "HEAD"])?;
    git(
        &repo,
        &["checkout", "-q", "-b", &format!("threads/{tidy}"), "main"],
    )?;
    write(&repo, "TIDY.md", "tidy")?;
    git(&repo, &["checkout", "-q", &on])?;
    let again = write(&repo, "NOTES.md", "notes")?;
    super::reconcile::pass(&state).await?;
    // The pass kept the refrozen change's review, so opening it downloads no history.
    let deep = deep_fetches();
    let refrozen = detail(accepted.id.clone()).await?.0;
    assert_eq!(deep_fetches(), deep, "a refrozen change's review is kept");
    let head = git(&repo, &["rev-parse", &branch])?;
    assert_eq!(
        (
            refrozen.state.as_str(),
            refrozen.base_sha.as_deref(),
            refrozen.head_sha.as_str()
        ),
        ("pending", Some(again.as_str()), head.as_str())
    );
    assert!(refrozen.can_approve && refrozen.blockers.is_empty());
    let files: Vec<_> = refrozen
        .files
        .as_ref()
        .unwrap()
        .iter()
        .map(|file| file["path"].clone())
        .collect();
    assert_eq!(files, vec![json!("README.md")]);

    // Main keeps moving: each pass freezes the change again at a new head, keeps its review
    // and deletes the one it replaced, so main commits add no rows.
    let rows = || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT (SELECT count(*) FROM source_change_patches),(SELECT count(*) FROM source_change_landings)",
        )
        .fetch_one(&pool)
    };
    let kept = rows().await?;
    let deep = deep_fetches();
    for n in 0..3 {
        write(&repo, &format!("MAIN-{n}.md"), "main")?;
        super::reconcile::pass(&state).await?;
    }
    assert_eq!(rows().await?, kept, "main commits add no rows");
    assert_eq!(
        deep_fetches(),
        deep,
        "the pass brings threads up to date from their three commits"
    );
    // The unsubmitted thread the pass brought up to date opens from its kept review.
    let (tidy_head, main) = (
        git(&repo, &["rev-parse", &format!("threads/{tidy}")])?,
        git(&repo, &["rev-parse", "main"])?,
    );
    assert_eq!(git(&repo, &["rev-parse", &format!("{tidy_head}^2")])?, main);
    let transfers = git_transfers();
    let opened = detail(format!("thread:{tidy}")).await?.0;
    assert_eq!(
        git_transfers(),
        transfers,
        "its first open downloads nothing"
    );
    assert_eq!(
        (opened.state.as_str(), opened.head_sha.as_str()),
        ("available", tidy_head.as_str())
    );
    let files: Vec<_> = opened
        .files
        .unwrap()
        .iter()
        .map(|f| f["path"].clone())
        .collect();
    assert_eq!(files, vec![json!("TIDY.md")]);
    let refrozen = detail(accepted.id.clone()).await?.0;
    assert_eq!(deep_fetches(), deep);
    let head = git(&repo, &["rev-parse", &branch])?;
    assert_eq!(
        (refrozen.state.as_str(), refrozen.head_sha.as_str()),
        ("pending", head.as_str())
    );

    // Rejecting records who rejected which head, keeps the branch in Our Git, and is idempotent.
    assert!(
        matches!(
            reject(refrozen.id.clone(), Uuid::new_v4(), &change).await,
            Err(AppError::Conflict(_))
        ),
        "a stale head is not rejected"
    );
    let rejection = Uuid::new_v4();
    let rejected = reject(refrozen.id.clone(), rejection, &head).await?.0;
    assert_eq!(
        (rejected.id.as_str(), rejected.state.as_str()),
        (refrozen.id.as_str(), "rejected")
    );
    assert!(!rejected.can_reject && !rejected.can_approve && !rejected.can_review);
    assert_eq!(
        git(&repo, &["rev-parse", &branch])?,
        head,
        "the thread branch stays in Our Git at the rejected head"
    );
    let retried = reject(refrozen.id.clone(), rejection, &head).await?.0;
    assert_eq!(
        (retried.id, retried.state),
        (rejected.id.clone(), "rejected".to_owned())
    );
    let by: Option<Uuid> =
        sqlx::query_scalar("SELECT rejected_by FROM source_submissions WHERE id=$1")
            .bind(operation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(by, Some(actor));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE action='source.reject' AND data->>'headSha'=$1"
        )
        .bind(&head)
        .fetch_one(&pool)
        .await?,
        1
    );
    let listed = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert!(
        listed["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["threadId"] != json!(thread) || item["state"] == "rejected")
    );
    // Pushing a new commit to the kept branch surfaces the new head as available again.
    git(&repo, &["checkout", "-q", &branch])?;
    let next_head = write(&repo, "FOLLOWUP.md", "new work after rejection")?;
    git(&repo, &["checkout", "-q", "main"])?;
    studio_identity::auth::bump_our_git_refs(&pool, "fixture/repo").await;
    changes::cache::invalidate_project(project);
    let relisted = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert!(
        relisted["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["threadId"] == json!(thread)
                && item["state"] == "available"
                && item["headSha"] == json!(next_head)),
        "a new commit on a kept rejected branch surfaces as available again"
    );

    // A live thread with nothing submitted is rejected by its operation; a merged one never is.
    let live = reject(
        format!("thread:{conflicting}"),
        Uuid::new_v4(),
        &git(&repo, &["rev-parse", &format!("threads/{conflicting}")])?,
    )
    .await?
    .0;
    assert_eq!(live.state, "rejected");
    let merged = thread_on("Already merged").await?;
    git(
        &repo,
        &["checkout", "-q", "-b", &format!("threads/{merged}"), "main"],
    )?;
    let landed = write(&repo, "MERGED.md", "merged")?;
    git(&repo, &["checkout", "-q", "main"])?;
    git(
        &repo,
        &[
            "merge",
            "--quiet",
            "--ff-only",
            &format!("threads/{merged}"),
        ],
    )?;
    assert!(matches!(
        reject(format!("thread:{merged}"), Uuid::new_v4(), &landed).await,
        Err(AppError::Conflict(_))
    ));
    assert!(
        !git(&repo, &["branch", "--list", &format!("threads/{merged}")])?.is_empty(),
        "nothing merged is deleted"
    );
    server.abort();
    Ok(())
}

#[derive(Clone, Copy)]
struct Fixture<'a> {
    state: &'a AppState,
    pool: &'a sqlx::PgPool,
    repo: &'a FsPath,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
}

/// Main conflicts with a finished thread whose environment is retired. Accepting its change
/// starts the thread again with one message; once the thread has merged main and settled,
/// the change returns for approval, and an approval survives a later clean move of main.
async fn finished_thread_resolves_its_conflict(
    fixture: &Fixture<'_>,
    thread: Uuid,
    head: &str,
) -> anyhow::Result<()> {
    let Fixture {
        state,
        pool,
        repo,
        user,
        org,
        project,
    } = *fixture;
    let actor = user.user_id;
    let branch = format!("threads/{thread}");
    let detail = |id: String| changes::detail(State(state.clone()), user, Path((org, project, id)));
    let work = || async {
        sqlx::query_scalar::<_, String>("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await
    };
    let (grant, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Rename the owner','Rename the owner')")
        .bind(thread).execute(pool).await?;
    // The member who started the thread can still read the project and run its threads.
    sqlx::query("UPDATE resources SET parent_id=$2 WHERE id=$1")
        .bind(thread)
        .bind(project)
        .execute(pool)
        .await?;
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Delivery fixture',ARRAY['read','execute'])")
        .bind(role).bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(role).execute(pool).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'fixture','Owner',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(org).bind(project).bind(thread).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'finished-conversation')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress) VALUES($1,$2,$3,$4,$5,$6,'finished-start',repeat('b',64),'completed','Renamed the owner')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,retire_reason) VALUES($1,'openshell','retired',2,'gone','tm-gone-2','capacity')")
        .bind(thread).execute(pool).await?;

    // Before anyone accepts it, the conflict names the step that moves it on, and nothing
    // is asked of the thread.
    let held = detail(format!("thread:{thread}")).await?.0;
    assert_eq!(
        (held.state.as_str(), held.held_reason.as_deref()),
        ("held", Some("conflict"))
    );
    assert!(
        held.blockers[0].contains(
            "in owner.rs. Accept the change, and Hamster starts the thread again to merge main"
        ),
        "{:?}",
        held.blockers
    );
    assert!(held.can_review);
    assert_eq!(work().await?, "completed");

    // Accepting it starts the finished thread again with one message from Studio.
    let operation = Uuid::new_v4();
    let accept = || {
        changes::review(
            State(state.clone()),
            user,
            Path((org, project, format!("thread:{thread}"))),
            Json(changes::ReviewInput {
                operation_id: operation,
                head_sha: head.to_owned(),
                title: None,
                description: None,
            }),
        )
    };
    let accepted = accept().await?.0;
    assert_eq!(
        (accepted.state.as_str(), accepted.held_reason.as_deref()),
        ("held", Some("resolving")),
        "{:?}",
        accepted.blockers
    );
    assert!(
        accepted.blockers[0]
            .contains("Hamster asked the thread to merge main and resolve the conflicts"),
        "{:?}",
        accepted.blockers
    );
    assert_eq!(work().await?, "queued");
    let asked = || async {
        sqlx::query_as::<_, (String, String)>("SELECT text,state FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id IS NULL AND operation_id LIKE 'base-conflict:%' ORDER BY sequence")
            .bind(thread)
            .fetch_all(pool)
            .await
    };
    let messages = asked().await?;
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0]
            .0
            .contains(&format!("merge origin/main into {branch}"))
            && messages[0].0.contains("owner.rs"),
        "{}",
        messages[0].0
    );
    assert_eq!(messages[0].1, "queued");
    // A retry of the same acceptance, the worker's pass and another read ask nothing more:
    // the thread works on it.
    let replayed = accept().await?.0;
    assert_eq!(replayed.id, accepted.id);
    super::reconcile::pass(state).await?;
    let waiting = detail(accepted.id.clone()).await?.0;
    assert_eq!(
        (waiting.state.as_str(), waiting.held_reason.as_deref()),
        ("held", Some("resolving"))
    );
    assert!(!waiting.can_approve);
    assert_eq!(asked().await?.len(), 1);
    assert_eq!(git(repo, &["rev-parse", &branch])?, head);

    // Its environment was retired with its sandbox, so the message asks for a new one.
    let mut tx = pool.begin().await?;
    assert!(!crate::team_work::minion::admission_ready(&mut tx, thread).await?);
    tx.commit().await?;
    let environment: (String, Option<String>, Option<String>, i64) = sqlx::query_as("SELECT phase,sandbox_id,retire_reason,generation FROM team_delivery_environments WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert_eq!(environment, ("requested".into(), None, None, 2));

    // The thread merges main, resolves the conflict and settles: its change returns for
    // approval at the thread's own head.
    git(repo, &["checkout", "-q", &branch])?;
    git(
        repo,
        &["merge", "--quiet", "-s", "ours", "-m", "Merge main", "main"],
    )?;
    let resolved = write(repo, "owner.rs", "renamed owner, stopped in error first")?;
    git(repo, &["checkout", "-q", "main"])?;
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    super::reconcile::pass(state).await?;
    let returned = detail(accepted.id.clone()).await?.0;
    assert_eq!(
        (returned.state.as_str(), returned.head_sha.as_str()),
        ("pending", resolved.as_str()),
        "{:?}",
        returned.blockers
    );
    assert!(returned.can_approve && returned.blockers.is_empty());
    sqlx::query("INSERT INTO team_validation_runs(thread_id,operation_id,generation,member_id,command,exit_code,revisions,environment,output_tail,started_at,finished_at) VALUES($1,'verdict-reject',2,$2,$3,1,$4,$5,$6,now(),now())")
        .bind(thread).bind(actor).bind(json!(["oss-verdict","run","--all"]))
        .bind(json!({"/sandbox/repos/repo":{"commit":resolved,"dirty":false}}))
        .bind(json!({"workingDirectory":"/sandbox/repos/repo", "verdictPayload":{"verdicts":[{"decision":"reject"}]}}))
        .bind("failed check\n  exact output\n").execute(pool).await?;
    let without_verdict = detail(accepted.id.clone()).await?.0;
    assert!(without_verdict.can_approve && without_verdict.blockers.is_empty());
    assert!(
        without_verdict
            .checks
            .iter()
            .all(|check| check.get("verdictMode").is_none() && check["name"] != "oss-verdict"),
        "VERDICT_MODE defaults off, so no verdict is attached: {:?}",
        without_verdict.checks
    );
    sqlx::query("INSERT INTO project_variables(id,project_id,name,value,environment,kind) VALUES($1,$2,'VERDICT_MODE','report','','variable')")
        .bind(Uuid::new_v4())
        .bind(project)
        .execute(pool)
        .await?;
    changes::cache::invalidate_project(project);
    let with_verdict = detail(accepted.id.clone()).await?.0;
    assert!(with_verdict.can_approve && with_verdict.blockers.is_empty());
    let verdict = with_verdict
        .checks
        .iter()
        .find(|check| check["name"] == "Project verdict")
        .expect("the --all run reports the project verdict");
    assert_eq!(verdict["verdictMode"], "report");
    assert_eq!(verdict["reportOnly"], true);
    assert_eq!(verdict["state"], "failed");
    assert_eq!(verdict["output"], "failed check\n  exact output\n");
    assert_eq!(
        verdict["verdictPayload"]["verdicts"][0]["decision"],
        "reject"
    );
    assert_eq!(asked().await?.len(), 1);
    assert_eq!(
        work().await?,
        "completed",
        "a resolved conflict asks nothing more"
    );

    // Main moves again, cleanly, after the approval and before the merge: the approved head
    // merges into main as it is now, so the change lands with no second approval.
    let approved = changes::approve(
        State(state.clone()),
        user,
        Path((org, project, returned.id.clone())),
        Json(changes::ApprovalInput {
            operation_id: Uuid::new_v4(),
            head_sha: resolved.clone(),
            base_sha: None,
            merge_method: None,
        }),
    )
    .await?
    .0;
    assert_eq!(approved.state, "approved");
    let later = write(repo, "LATER.md", "later")?;
    // The fixture repository refuses a push to the branch it has checked out.
    git(repo, &["checkout", "-q", "--detach"])?;
    crate::source::merge::reconcile(state).await?;
    crate::source::merge::reconcile(state).await?;
    let landed = detail(returned.id.clone()).await?.0;
    assert_eq!(landed.state, "merged", "{:?}", landed.blockers);
    assert_eq!(
        git(repo, &["rev-parse", "main^1", "main^2"])?,
        format!("{later}\n{resolved}"),
        "main merged the approved head into the base as it is now"
    );
    assert_eq!(
        git(repo, &["rev-parse", &branch])?,
        resolved,
        "the thread branch did not have to move"
    );
    git(repo, &["checkout", "-q", "main"])?;
    Ok(())
}

/// Requests that fetch a branch's history (`Checkout::fetch`; one fetch may take several),
/// the download a review avoids. The database tests run one at a time, so one count serves
/// them all.
pub(super) fn deep_fetches() -> usize {
    crate::source::git::branch_fetch_count()
}

#[derive(Clone)]
struct HttpFixture {
    root: std::path::PathBuf,
    repo: std::path::PathBuf,
    name: &'static str,
    git_requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

pub(crate) async fn http_fixture(
    root: std::path::PathBuf,
    repo: std::path::PathBuf,
    name: &'static str,
) -> anyhow::Result<(
    String,
    tokio::task::JoinHandle<()>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
)> {
    let git_requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let state = HttpFixture {
        root,
        repo,
        name,
        git_requests: git_requests.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(source_http).with_state(state),
        )
        .await
        .unwrap();
    });
    Ok((
        format!("http://{address}/fixture/{name}.git"),
        server,
        git_requests,
    ))
}

async fn source_http(
    State(state): State<HttpFixture>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        != Some("Bearer source-review-fixture")
    {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or("").to_owned();
    if let Some(operation) = path.strip_prefix(&format!("/fixture/{}/api/", state.name)) {
        let params: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect();
        let result = if operation == "refs/branches" {
            metadata_refs(&state.repo, &params)
        } else if operation == "commits" {
            metadata_commits(&state.repo, &params)
        } else {
            return axum::http::StatusCode::NOT_FOUND.into_response();
        };
        return match result {
            Ok(value) => Json(value).into_response(),
            Err(_) => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    state
        .git_requests
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let method = request.method().as_str().to_owned();
    let content_type = request
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = match axum::body::to_bytes(request.into_body(), 1024 * 1024).await {
        Ok(body) => body,
        Err(_) => return axum::http::StatusCode::BAD_REQUEST.into_response(),
    };
    let output = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        use std::io::Write;
        let executable = git(&state.repo, &["--exec-path"])?;
        let mut child = Command::new(FsPath::new(&executable).join("git-http-backend"))
            .env("GIT_PROJECT_ROOT", &state.root)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("REQUEST_METHOD", method)
            .env("QUERY_STRING", query)
            .env(
                "PATH_INFO",
                path.replace(&format!("/fixture/{}.git", state.name), "/repo"),
            )
            .env("CONTENT_TYPE", content_type)
            .env("CONTENT_LENGTH", body.len().to_string())
            .env("REMOTE_USER", "source")
            // Our Git serves fetches of exact commits without file contents.
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "uploadpack.allowFilter")
            .env("GIT_CONFIG_VALUE_0", "true")
            .env("GIT_CONFIG_KEY_1", "uploadpack.allowAnySHA1InWant")
            .env("GIT_CONFIG_VALUE_1", "true")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        child.stdin.take().unwrap().write_all(&body)?;
        Ok(child.wait_with_output()?.stdout)
    })
    .await;
    let Ok(Ok(output)) = output else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some(boundary) = output.windows(4).position(|v| v == b"\r\n\r\n") else {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut response = axum::response::Response::builder();
    for line in String::from_utf8_lossy(&output[..boundary]).split("\r\n") {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("status") {
                if let Some(code) = value
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u16>().ok())
                {
                    response = response.status(code);
                }
            } else {
                response = response.header(name, value.trim());
            }
        }
    }
    response
        .body(axum::body::Body::from(output[boundary + 4..].to_vec()))
        .unwrap()
}

fn metadata_refs(
    repo: &FsPath,
    params: &std::collections::HashMap<String, String>,
) -> anyhow::Result<Value> {
    let output = git(
        repo,
        &[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname:strip=2) %(objectname)",
            "refs/heads/",
        ],
    )?;
    let prefix = params.get("prefix").map(String::as_str).unwrap_or("");
    let after = params.get("after").map(String::as_str).unwrap_or("");
    let n = params.get("n").and_then(|v| v.parse().ok()).unwrap_or(100);
    let mut refs: Vec<_> = output
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(name, _)| name.starts_with(prefix) && *name > after)
        .map(|(name, sha)| json!({"name":name,"sha":sha}))
        .collect();
    let more = refs.len() > n;
    refs.truncate(n);
    Ok(json!({"refs":refs,"more":more}))
}

fn metadata_commits(
    repo: &FsPath,
    params: &std::collections::HashMap<String, String>,
) -> anyhow::Result<Value> {
    let reference = params
        .get("ref")
        .ok_or_else(|| anyhow::anyhow!("missing ref"))?;
    let output = git(repo, &["log", "--format=%H %P", "-n", "200", reference])?;
    let commits: Vec<_> = output
        .lines()
        .map(|line| {
            let mut parts = line.split_whitespace();
            let sha = parts.next().unwrap();
            json!({"sha":sha,"parents":parts.collect::<Vec<_>>()})
        })
        .collect();
    Ok(json!({"sha":git(repo, &["rev-parse", reference])?,"commits":commits,"more":false}))
}
