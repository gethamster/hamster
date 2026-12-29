//! A delivery thread's change reviewed from its card, over Postgres and a real Our Git remote:
//! the thread's `sourceChange` on the member's own Git access, and `submit_change`,
//! `approve_change` and `ask_for_changes` as the member, each refused without its permission;
//! then the same submit, approve and reject by path (`changes/<changeId>/...`), with no card.
use super::tests::{as_chatgpt, conforms};
use super::*;
use crate::system_mcp::{events, tests::call_as};
use crate::{agent_access, error::AppResult};
use std::{
    path::Path as FsPath,
    process::{Command, Stdio},
    time::Duration,
};

fn git(root: &FsPath, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Source fixture")
        .env("GIT_AUTHOR_EMAIL", "source@localhost")
        .env("GIT_COMMITTER_NAME", "Source fixture")
        .env("GIT_COMMITTER_EMAIL", "source@localhost")
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "fixture Git operation failed: {args:?}"
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

fn commit(root: &FsPath, contents: &str) -> anyhow::Result<String> {
    std::fs::write(root.join("file with spaces.txt"), contents)?;
    git(root, &["add", "."])?;
    git(root, &["commit", "--quiet", "-m", contents])?;
    git(root, &["rev-parse", "HEAD"])
}

/// A member of `org` holding `actions` there, connected as ChatGPT to `project`.
async fn member(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    name: &str,
    actions: &[&str],
) -> anyhow::Result<Grant> {
    let (user, role) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(user)
        .bind(name)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(user)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(role)
        .bind(org)
        .bind(format!("{name} fixture"))
        .bind(actions)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(user).bind(role).execute(pool).await?;
    let mut grant = Grant {
        id: Uuid::new_v4(),
        actor_id: user,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Changes',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(user).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await?;
    as_chatgpt(pool, &mut grant, &format!("dcr_{}", "e".repeat(43))).await?;
    Ok(grant)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_card_reviews_a_thread_change_as_the_member() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_card_change", change_review).await
}

async fn change_review(pool: sqlx::PgPool) -> anyhow::Result<()> {
    unsafe {
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
    }
    let state = events::tests::state_for(pool.clone()).await?;
    let origin = state.config.origin().to_owned();

    // People: an owner who started the thread, a member who may submit and merge, one who may
    // only read Git, and one who can't read Git or comment.
    let owner = Uuid::new_v4();
    let project = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Cards','cards')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    tx.commit().await?;
    let starter = member(&pool, org, project, "Starter", &["read", "comment"]).await?;
    let full = member(
        &pool,
        org,
        project,
        "Merger",
        &["read", "comment", "git_read", "git_write", "git_merge"],
    )
    .await?;
    let reader = member(
        &pool,
        org,
        project,
        "Reader",
        &["read", "comment", "git_read"],
    )
    .await?;
    let blind = member(&pool, org, project, "Viewer", &["read"]).await?;
    let (thread, _) = events::tests::work(&pool, &starter).await?;
    sqlx::query("UPDATE team_work SET state='completed',updated_at=now()-interval '1 hour' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;

    // Our Git: a bare remote served with pushes enabled, and the thread's branch one commit
    // ahead of main.
    let root = tempfile::tempdir()?;
    git(
        root.path(),
        &[
            "init",
            "--bare",
            "--quiet",
            "--initial-branch=main",
            "repo.git",
        ],
    )?;
    let bare = root.path().join("repo.git");
    git(
        root.path(),
        &["init", "--quiet", "--initial-branch=main", "work"],
    )?;
    let work = root.path().join("work");
    commit(&work, "original")?;
    let bare_path = bare.to_str().unwrap();
    git(&work, &["push", "--quiet", bare_path, "main"])?;
    let branch = format!("threads/{thread}");
    git(&work, &["checkout", "--quiet", "-b", &branch])?;
    let head = commit(&work, "first change")?;
    git(&work, &["push", "--quiet", bare_path, &branch])?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let executable = git(&work, &["--exec-path"])?;
    let mut daemon = tokio::process::Command::new(FsPath::new(&executable).join("git-daemon"))
        .args([
            "--export-all",
            "--reuseaddr",
            "--enable=receive-pack",
            "--listen=127.0.0.1",
        ])
        .arg(format!("--port={port}"))
        .arg(format!("--base-path={}", root.path().display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let address = format!("127.0.0.1:{port}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(&address).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let repository = Uuid::new_v4();
    let key = repository.simple().to_string();
    let remote = format!("git://{address}/repo.git");
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(owner)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
        .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;

    let call = |grant: &Grant, name: &'static str, arguments: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            let response = call_as(state, grant, Some(guard), name, arguments).await?;
            anyhow::Ok(response["result"].clone())
        }
    };
    let read = |grant: &Grant| call(grant, "read", json!({"path": format!("threads/{thread}")}));
    let next_step = |result: &Value| {
        result["content"][1]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let link = |id: &str| links::change(&origin, project, id);

    // (a) A delivered thread's change, for a member who may submit it.
    let delivered = read(&full).await?;
    assert_eq!(delivered["isError"], false, "{delivered}");
    let change = &delivered["structuredContent"]["sourceChange"];
    let live = format!("thread:{thread}:{repository}");
    assert_eq!(
        (&change["id"], &change["provider"], &change["state"]),
        (&json!(live), &json!("our_git"), &json!("available")),
        "{change}"
    );
    assert_eq!(
        (
            &change["canReview"],
            &change["canApprove"],
            &change["access"]
        ),
        (
            &json!(true),
            &json!(false),
            &json!({"review": true, "approve": true})
        )
    );
    assert_eq!(
        (&change["headSha"], &change["project"], &change["branch"]),
        (&json!(head), &json!("Cards"), &json!(branch))
    );
    assert_eq!(
        change["files"],
        json!([{"path":"file with spaces.txt","additions":1,"deletions":1}])
    );
    assert_eq!(change["fileCount"], 1);
    assert_eq!(change["studioUrl"], link(&live));
    assert!(change.get("diff").is_none() && !delivered.to_string().contains("first change\n"));
    assert!(
        delivered["structuredContent"]["untrusted"]
            .as_array()
            .unwrap()
            .contains(&json!("sourceChange"))
    );
    assert_eq!(
        next_step(&delivered),
        format!(
            "Delivered. The change is ready to submit for review — submit it with update changes/{live}/submission?key=<key>&head={head}, or in Hamster: {}",
            link(&live)
        )
    );
    let card = call(&full, "show_thread", json!({"thread_id": thread})).await?;
    assert_eq!(conforms(Card::ShowThread, &card), Ok(()));
    assert_eq!(card["structuredContent"]["sourceChange"], *change);
    // The card alone gets a one-time approval for the step its person may take: in widget-only
    // `_meta`, never in what the model reads, and never on the path tool's read.
    let offered = &card["_meta"][approvals::APPROVAL_META];
    let submit_approval = offered["submit_change"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        !submit_approval.is_empty() && offered.get("approve_change").is_none(),
        "{offered}"
    );
    for model_visible in [&card["content"], &card["structuredContent"]] {
        assert!(!model_visible.to_string().contains(&submit_approval));
    }
    assert!(delivered.get("_meta").is_none(), "{delivered}");
    // Reading Git without write: the same change, nothing to submit.
    let read_only = read(&reader).await?;
    let change = &read_only["structuredContent"]["sourceChange"];
    assert_eq!(
        (&change["state"], &change["canReview"], &change["access"]),
        (
            &json!("available"),
            &json!(false),
            &json!({"review": false, "approve": false})
        )
    );
    assert!(next_step(&read_only).starts_with(
        "Delivered. The change waits for someone with write access to Git to submit it: "
    ));
    // Without git_read the thread reads as before, with no change.
    let unseen = read(&blind).await?;
    assert_eq!(unseen["isError"], false, "{unseen}");
    assert!(
        unseen["structuredContent"]["sourceChange"].is_null(),
        "{unseen}"
    );
    // While the thread still works with nothing submitted, Git isn't read.
    sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    assert!(read(&full).await?["structuredContent"]["sourceChange"].is_null());
    sqlx::query("UPDATE team_work SET state='completed',updated_at=now()-interval '1 hour' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;

    // (b) Submitting needs git_write; the refusal is the card's outcome.
    let submissions = || async {
        AppResult::Ok(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM source_submissions WHERE thread_id=$1",
            )
            .bind(thread)
            .fetch_one(&pool)
            .await?,
        )
    };
    let submit = |operation: Uuid, approval: &str| json!({"change_id": live, "head_sha": head, "operation_id": operation, "approval": approval});
    // Without the card's approval, or with a made-up one, nothing is submitted.
    let unapproved = call(
        &full,
        "submit_change",
        json!({"change_id": live, "head_sha": head, "operation_id": Uuid::new_v4()}),
    )
    .await?;
    assert_eq!(
        unapproved["structuredContent"]["error"]["code"], "invalid_input",
        "{unapproved}"
    );
    // A made-up approval, or a card given none, is a conflict: the card re-reads for a new one.
    for approval in ["made-up", ""] {
        let refused = call(&full, "submit_change", submit(Uuid::new_v4(), approval)).await?;
        assert_eq!(
            refused["structuredContent"]["error"]["code"], "conflict",
            "{refused}"
        );
    }
    assert_eq!(submissions().await?, 0);
    // The card offers a reader no submit; an approval made for them is still refused by Git.
    let reader_approval =
        approvals::mint(&pool, &reader, ChangeAction::Submit, &live, &head).await?;
    let refused = call(
        &reader,
        "submit_change",
        submit(Uuid::new_v4(), &reader_approval),
    )
    .await?;
    assert_eq!(refused["isError"], false, "{refused}");
    assert_eq!(
        (
            &refused["structuredContent"]["error"]["code"],
            &refused["structuredContent"]["error"]["recovery"]
        ),
        (
            &json!("forbidden"),
            &json!("You need write access to Git on this project to submit it.")
        )
    );
    assert_eq!(submissions().await?, 0);
    let since: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT now()").fetch_one(&pool).await?;
    let operation = Uuid::new_v4();
    let submission = format!("submission:{operation}");
    let submitted = call(&full, "submit_change", submit(operation, &submit_approval)).await?;
    assert_eq!(
        submitted["structuredContent"],
        json!({"changeId": submission, "state": "pending", "headSha": head, "mergeSha": null, "provider": "our_git", "repositoryId": repository.to_string(), "studioUrl": link(&submission)}),
        "{submitted}"
    );
    let replayed = call(&full, "submit_change", submit(operation, &submit_approval)).await?;
    assert_eq!(
        replayed["structuredContent"],
        submitted["structuredContent"]
    );
    assert_eq!(submissions().await?, 1, "the same click is one submission");
    // A spent approval is refused for any other operation.
    let reused = call(
        &full,
        "submit_change",
        submit(Uuid::new_v4(), &submit_approval),
    )
    .await?;
    assert_eq!(
        reused["structuredContent"]["error"]["code"], "conflict",
        "{reused}"
    );
    assert_eq!(submissions().await?, 1);
    let requested_by: Uuid =
        sqlx::query_scalar("SELECT requested_by FROM source_submissions WHERE id=$1")
            .bind(operation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(requested_by, full.actor_id, "submitted as the member");
    let audited = |label: &'static str| {
        let pool = pool.clone();
        async move {
            AppResult::Ok(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'operation'=$1 AND data->>'succeeded'='true'")
                .bind(label).fetch_one(&pool).await?)
        }
    };
    assert_eq!(audited("mcp_apps.submit_change").await?, 2);
    let pending = read(&full).await?;
    let change = &pending["structuredContent"]["sourceChange"];
    assert_eq!(
        (&change["id"], &change["state"], &change["canApprove"]),
        (&json!(submission), &json!("pending"), &json!(true)),
        "{change}"
    );
    assert!(next_step(&pending).starts_with("The change is awaiting your approval"));
    // The events sweep notices the submission, though the thread's own state didn't move.
    let changed =
        events::store::changed_threads(&pool, &full, &[full.project_id], None, since, false)
            .await?;
    assert!(
        changed.iter().any(|(_, id, _)| *id == thread),
        "{changed:?}"
    );

    // (c) Approving needs git_merge and the exact submitted commit.
    let card = call(&full, "show_thread", json!({"thread_id": thread})).await?;
    let offered = &card["_meta"][approvals::APPROVAL_META];
    let approve_approval = offered["approve_change"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        !approve_approval.is_empty() && offered.get("submit_change").is_none(),
        "{offered}"
    );
    let approve = |sha: &str, approval: &str| json!({"change_id": submission, "head_sha": sha, "operation_id": Uuid::new_v4(), "approval": approval});
    let reader_approval =
        approvals::mint(&pool, &reader, ChangeAction::Approve, &submission, &head).await?;
    let refused = call(&reader, "approve_change", approve(&head, &reader_approval)).await?;
    assert_eq!(
        refused["structuredContent"]["error"]["recovery"],
        "You need merge access to Git on this project to approve it.",
        "{refused}"
    );
    // Another head's approval can't approve this one, and Git refuses a head that moved.
    let elsewhere = call(
        &full,
        "approve_change",
        approve(&"b".repeat(40), &approve_approval),
    )
    .await?;
    assert_eq!(
        elsewhere["structuredContent"]["error"]["code"], "conflict",
        "{elsewhere}"
    );
    let moved = "b".repeat(40);
    let stale_approval =
        approvals::mint(&pool, &full, ChangeAction::Approve, &submission, &moved).await?;
    let stale = call(&full, "approve_change", approve(&moved, &stale_approval)).await?;
    assert_eq!(stale["isError"], false, "{stale}");
    assert_eq!(
        (
            &stale["structuredContent"]["error"]["code"],
            &stale["structuredContent"]["error"]["recovery"]
        ),
        (
            &json!("conflict"),
            &json!("This change moved since you looked. Review it again.")
        )
    );
    let approved = call(&full, "approve_change", approve(&head, &approve_approval)).await?;
    assert_eq!(
        (
            &approved["structuredContent"]["changeId"],
            &approved["structuredContent"]["state"]
        ),
        (&json!(submission), &json!("approved")),
        "{approved}"
    );
    assert_eq!(audited("mcp_apps.approve_change").await?, 1);
    assert!(next_step(&read(&full).await?).starts_with("Approved; merging now: "));
    // The merge worker merges it.
    let worker = tokio::spawn(crate::source::run(state.clone()));
    let merged = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let state: String =
                sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
                    .bind(operation)
                    .fetch_one(&pool)
                    .await?;
            if state != "approved" {
                return anyhow::Ok(state);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    worker.abort();
    assert_eq!(merged??, "merged");
    let done = read(&full).await?;
    let change = &done["structuredContent"]["sourceChange"];
    let merge = git(&bare, &["rev-parse", "main"])?;
    assert_eq!(
        (&change["state"], &change["mergeSha"]),
        (&json!("merged"), &json!(merge)),
        "{change}"
    );
    assert_eq!(
        next_step(&done),
        format!("Merged as {}: {}", merge, link(&submission))
    );

    // (f) Asking for changes is the member's own message, as Studio's composer sends it.
    let commands = |actor: Uuid| {
        let pool = pool.clone();
        async move {
            AppResult::Ok(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM commands WHERE actor_id=$1 AND kind='external:message'",
                )
                .bind(actor)
                .fetch_one(&pool)
                .await?,
            )
        }
    };
    let ask = |thread: Uuid, operation: Uuid, approval: &str| json!({"thread_id": thread, "message": "Make the button blue.", "operation_id": operation, "approval": approval});
    // Exercise the two independent permissions on live delivery work, through both entry points.
    let commenter = member(&pool, org, project, "Commenter", &["read", "comment"]).await?;
    let executor = member(&pool, org, project, "Executor", &["read", "execute"]).await?;
    let marker_failure = member(
        &pool,
        org,
        project,
        "Marker failure commenter",
        &["read", "comment"],
    )
    .await?;
    let projection_failure = member(
        &pool,
        org,
        project,
        "Projection failure commenter",
        &["read", "comment", "execute"],
    )
    .await?;
    sqlx::query("CREATE FUNCTION reject_card_undelivered_marker() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture rejects delivery marker'; END; $$")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let delivery = || async {
        anyhow::Ok(sqlx::query_scalar::<_, Value>(
            "SELECT jsonb_build_object('work',to_jsonb(w),'deliveries',COALESCE((SELECT jsonb_agg(to_jsonb(d) ORDER BY d.id) FROM team_deliveries d WHERE d.thread_id=w.thread_id),'[]'::jsonb)) FROM team_work w WHERE w.thread_id=$1",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?)
    };
    let mut permission_results = Vec::new();
    // Comment access stores a comment; execute access is also needed to send it to live work.
    for (grant, missing, reject_marker, reject_projection) in [
        (&commenter, "execute", false, false),
        (&marker_failure, "execute", true, false),
        (&projection_failure, "read", false, true),
        (&executor, "comment", false, false),
        (&blind, "comment", false, false),
    ] {
        let binding = approvals::ask_binding(&thread.to_string());
        let approval =
            approvals::mint(&pool, grant, ChangeAction::AskForChanges, &binding, "").await?;
        let before = delivery().await?;
        let operation = Uuid::new_v4();
        if reject_marker {
            sqlx::query(&format!(
                "CREATE TRIGGER reject_card_undelivered_marker BEFORE UPDATE ON commands FOR EACH ROW WHEN (NEW.actor_id='{}'::uuid AND NEW.state='undelivered') EXECUTE FUNCTION reject_card_undelivered_marker()",
                grant.actor_id
            ))
            .execute(&pool)
            .await?;
        }
        let projection_deny = Uuid::new_v4();
        if reject_projection {
            // Precommit checks pass; the inserted comment revokes access for the first projection.
            sqlx::query(&format!(
                "CREATE FUNCTION refuse_card_postcommit_projection() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT '{projection_deny}'::uuid,org_id,'{project}'::uuid,'user',NEW.author_id,role_id,'deny' FROM authz_grants WHERE org_id='{org}'::uuid AND subject_type='user' AND subject_id=NEW.author_id AND effect='allow' LIMIT 1; RETURN NEW; END; $$"
            ))
            .execute(&pool)
            .await?;
            sqlx::query(&format!(
                "CREATE TRIGGER refuse_card_postcommit_projection AFTER INSERT ON workspace_messages FOR EACH ROW WHEN (NEW.author_id='{}'::uuid) EXECUTE FUNCTION refuse_card_postcommit_projection()",
                grant.actor_id
            ))
            .execute(&pool)
            .await?;
        }
        let card = call(grant, "ask_for_changes", ask(thread, operation, &approval)).await;
        if reject_marker {
            sqlx::query("DROP TRIGGER reject_card_undelivered_marker ON commands")
                .execute(&pool)
                .await?;
        }
        if reject_projection {
            sqlx::query("DROP TRIGGER refuse_card_postcommit_projection ON workspace_messages")
                .execute(&pool)
                .await?;
            sqlx::query("DROP FUNCTION refuse_card_postcommit_projection()")
                .execute(&pool)
                .await?;
        }
        let card = card?;
        let after_card = delivery().await?;
        let stored_messages: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM workspace_messages WHERE thread_id=$1 AND author_id=$2",
        )
        .bind(thread)
        .bind(grant.actor_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            stored_messages,
            i64::from(missing == "execute" || reject_projection)
        );
        assert_eq!(commands(grant.actor_id).await?, stored_messages);
        if missing == "execute" || reject_projection {
            let stored: Value = sqlx::query_scalar("SELECT jsonb_build_object('request',request,'state',state,'result',result) FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND kind='external:message'")
                .bind(org)
                .bind(grant.actor_id)
                .bind(format!("{CARD_KEY_PREFIX}{operation}"))
                .fetch_one(&pool)
                .await?;
            assert_eq!(
                stored["state"],
                if reject_marker || reject_projection {
                    "pending"
                } else {
                    "undelivered"
                }
            );
            assert!(stored["result"].is_null(), "{stored}");
            assert_eq!(stored["request"]["threadId"], thread.to_string());
            assert_eq!(
                stored["request"]["payload"]["text"],
                "Make the button blue."
            );
            let member_state = crate::member_state(&state).await?;
            let viewed =
                crate::workspace::project_thread(&member_state, full.actor_id, thread).await?;
            let comments: Vec<_> = viewed["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["authorId"] == grant.actor_id.to_string())
                .collect();
            assert_eq!(comments.len(), 1, "{viewed}");
            assert_eq!(
                comments[0]["author"],
                if reject_projection {
                    "Projection failure commenter"
                } else if reject_marker {
                    "Marker failure commenter"
                } else {
                    "Commenter"
                }
            );
            assert_eq!(comments[0]["text"], "Make the button blue.");
        }
        let path = call(
            grant,
            "message",
            json!({"path": format!("threads/{thread}?key={}", Uuid::new_v4()), "body": "Make the button blue."}),
        )
        .await?;
        let after_path = delivery().await?;
        if reject_projection {
            sqlx::query("DELETE FROM authz_grants WHERE id=$1")
                .bind(projection_deny)
                .execute(&pool)
                .await?;
        }
        permission_results.push((
            missing,
            reject_projection,
            card,
            path,
            before,
            after_card,
            after_path,
        ));
    }
    sqlx::query("DROP FUNCTION reject_card_undelivered_marker()")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    for (missing, reject_projection, card, path, before, after_card, after_path) in
        permission_results
    {
        assert_eq!(after_card, before, "card refusal missing {missing}: {card}");
        assert_eq!(after_path, before, "path refusal missing {missing}: {path}");
        assert_eq!(
            path["structuredContent"]["error"],
            json!({
                "code": "forbidden",
                "status": 403,
                "message": "You do not have access to this action.",
                "retryable": false,
                "recovery": crate::system_mcp::tools::THREAD_MESSAGE_RECOVERY
            }),
            "path missing {missing}: {path}"
        );
        assert_eq!(
            card["structuredContent"]["error"],
            json!({
                "code": "forbidden",
                "status": 403,
                "message": "You do not have access to this action.",
                "retryable": false,
                "recovery": if reject_projection {
                    "Your message was posted on the thread as your comment. Access was refused after it was posted. Do not send it again.".to_owned()
                } else if missing == "execute" {
                    "Your message was posted on the thread as your comment. It was not sent to the running work because that needs execute access. Do not send it again.".to_owned()
                } else {
                    format!("You need {missing} access on this thread.")
                }
            }),
            "card missing {missing}: {card}"
        );
    }
    let ask_binding = approvals::ask_binding(&thread.to_string());
    // A finished thread's card carries the approval for asking.
    let card = call(&full, "show_thread", json!({"thread_id": thread})).await?;
    let ask_approval = card["_meta"][approvals::APPROVAL_META]["ask_for_changes"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(!ask_approval.is_empty(), "{}", card["_meta"]);
    let blind_approval =
        approvals::mint(&pool, &blind, ChangeAction::AskForChanges, &ask_binding, "").await?;
    let refused = call(
        &blind,
        "ask_for_changes",
        ask(thread, Uuid::new_v4(), &blind_approval),
    )
    .await?;
    assert_eq!(
        (
            &refused["structuredContent"]["error"]["code"],
            &refused["structuredContent"]["error"]["recovery"]
        ),
        (
            &json!("forbidden"),
            &json!("You need comment access on this thread.")
        ),
        "{refused}"
    );
    assert_eq!(commands(blind.actor_id).await?, 0);
    // Without the card's approval, with a made-up one, or with an expired one, nothing is sent.
    let unapproved = call(&full, "ask_for_changes", json!({"thread_id": thread, "message": "Make the button blue.", "operation_id": Uuid::new_v4()})).await?;
    assert_eq!(
        unapproved["structuredContent"]["error"]["code"], "invalid_input",
        "{unapproved}"
    );
    let made_up = call(
        &full,
        "ask_for_changes",
        ask(thread, Uuid::new_v4(), "made-up"),
    )
    .await?;
    assert_eq!(
        made_up["structuredContent"]["error"]["code"], "conflict",
        "{made_up}"
    );
    let stale =
        approvals::mint(&pool, &full, ChangeAction::AskForChanges, &ask_binding, "").await?;
    sqlx::query("UPDATE mcp_card_approvals SET expires_at=now()-interval '1 second' WHERE approval_hash=sha256($1::bytea)")
        .bind(stale.as_bytes())
        .execute(&pool)
        .await?;
    let expired = call(
        &full,
        "ask_for_changes",
        ask(thread, Uuid::new_v4(), &stale),
    )
    .await?;
    assert_eq!(
        expired["structuredContent"]["error"]["recovery"],
        "This card was open too long. Try again.",
        "{expired}"
    );
    assert_eq!(commands(full.actor_id).await?, 0);
    let elsewhere = call(
        &full,
        "ask_for_changes",
        ask(Uuid::new_v4(), Uuid::new_v4(), &ask_approval),
    )
    .await?;
    assert_eq!(
        elsewhere["structuredContent"]["error"]["code"], "not_found",
        "{elsewhere}"
    );
    // As `team.start` makes it, the delivery agent's conversation is its own, apart from the
    // thread's Chief conversation the message reaches (`events::tests::work` shares them).
    sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=(SELECT conversation_id FROM team_work WHERE thread_id=$1)")
        .bind(thread)
        .execute(&pool)
        .await?;
    let operation = Uuid::new_v4();
    let asked = call(
        &full,
        "ask_for_changes",
        ask(thread, operation, &ask_approval),
    )
    .await?;
    let stored: Value = sqlx::query_scalar("SELECT request FROM commands WHERE actor_id=$1 AND operation_id=$2 AND kind='external:message'")
        .bind(full.actor_id)
        .bind(format!("{CARD_KEY_PREFIX}{operation}"))
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        (
            &stored["action"],
            &stored["payload"],
            &stored["expectedVersion"]
        ),
        (
            &json!("message"),
            &json!({"text": "Make the button blue."}),
            &Value::Null
        ),
        "the composer's own command: {stored}"
    );
    match asked["structuredContent"]["error"]["code"].as_str() {
        None => assert_eq!(
            asked["structuredContent"],
            json!({"threadId": thread, "sent": true, "studioUrl": links::thread(&origin, &thread.to_string())})
        ),
        // No Chief runs in this process: the message stays in the thread, undelivered.
        Some(code) => assert!(matches!(code, "unavailable" | "internal"), "{asked}"),
    }
    let work: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        work, "completed",
        "a message never revives a completed thread"
    );
    let audited_asks: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'operation'='mcp_apps.ask_for_changes'")
        .fetch_one(&pool)
        .await?;
    assert_eq!(audited_asks, 10, "each ask is audited, refused or not");

    // (g) The same steps by path, which the model calls itself: no card and no approval, on
    // the member's own Git permissions. The thread's branch gets a new commit on the merged
    // base.
    let checkout = root.path().join("work");
    let advance = |contents: &'static str| {
        git(&checkout, &["fetch", "--quiet", bare_path, "main"])?;
        git(
            &checkout,
            &["checkout", "--quiet", "-B", &branch, "FETCH_HEAD"],
        )?;
        let head = commit(&checkout, contents)?;
        git(
            &checkout,
            &["push", "--quiet", "--force", bare_path, &branch],
        )?;
        anyhow::Ok(head)
    };
    let head = advance("second change")?;
    let path = |grant: &Grant, verb: &'static str, path: String| {
        let result = call(grant, verb, json!({"path": path}));
        async move { anyhow::Ok(result.await?["structuredContent"].clone()) }
    };
    let code = |refused: &Value| refused["error"]["code"].clone();
    // The list carries the recorded submissions without their patches. (Live thread branches
    // come from the Git host's metadata API, which this fixture's `git://` remote lacks.)
    let listed = path(&full, "read", "changes".into()).await?;
    let merged = listed["changes"]
        .as_array()
        .and_then(|changes| changes.iter().find(|change| change["id"] == submission))
        .unwrap_or_else(|| panic!("the merged submission is listed: {listed}"));
    assert_eq!(
        (&merged["state"], &merged["threadId"], &merged["studioUrl"]),
        (&json!("merged"), &json!(thread), &json!(link(&submission))),
        "{merged}"
    );
    assert!(merged.get("diff").is_none(), "a list carries no patch");
    assert_eq!(listed["untrusted"], json!(["changes", "errors"]));
    let blind_list = path(&blind, "read", "changes".into()).await?;
    assert_eq!(code(&blind_list), "forbidden", "{blind_list}");
    let one = path(&full, "read", format!("changes/{live}")).await?;
    assert_eq!(
        (
            &one["state"],
            &one["headSha"],
            &one["canReview"],
            &one["canApprove"],
            &one["studioUrl"]
        ),
        (
            &json!("available"),
            &json!(head),
            &json!(true),
            &json!(false),
            &json!(link(&live))
        ),
        "{one}"
    );
    assert!(
        one["diff"]
            .as_str()
            .unwrap_or_default()
            .contains("second change"),
        "{one}"
    );
    let unseen = path(&blind, "read", format!("changes/{live}")).await?;
    assert!(
        matches!(code(&unseen).as_str(), Some("forbidden" | "not_found")),
        "{unseen}"
    );
    let step = |change: &str, step: &str, key: &str, head: &str| {
        format!("changes/{change}/{step}?key={key}&head={head}")
    };
    // Submitting needs Write Git, and freezes the exact head once per key.
    let refused = path(
        &reader,
        "update",
        step(&live, "submission", "path-1", &head),
    )
    .await?;
    assert_eq!(code(&refused), "forbidden", "{refused}");
    assert_eq!(submissions().await?, 1);
    let submitted = path(&full, "update", step(&live, "submission", "path-1", &head)).await?;
    let submission = submitted["changeId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(submission.starts_with("submission:"), "{submitted}");
    assert_eq!(
        submitted,
        json!({"changeId": submission, "state": "pending", "headSha": head, "mergeSha": null, "provider": "our_git", "repositoryId": repository.to_string(), "studioUrl": link(&submission)})
    );
    assert_eq!(
        path(&full, "update", step(&live, "submission", "path-1", &head)).await?,
        submitted,
        "a retry with the same key is the same submission"
    );
    assert_eq!(submissions().await?, 2);
    // Approving needs Merge Git and the exact submitted head; no card approval is involved.
    let refused = path(
        &reader,
        "update",
        step(&submission, "approval", "path-2", &head),
    )
    .await?;
    assert_eq!(code(&refused), "forbidden", "{refused}");
    let moved = path(
        &full,
        "update",
        step(&submission, "approval", "path-2", &"b".repeat(40)),
    )
    .await?;
    assert_eq!(code(&moved), "conflict", "{moved}");
    let approved = path(
        &full,
        "update",
        step(&submission, "approval", "path-3", &head),
    )
    .await?;
    assert_eq!(
        (&approved["changeId"], &approved["state"]),
        (&json!(submission), &json!("approved")),
        "{approved}"
    );
    let id: Uuid = submission["submission:".len()..].parse()?;
    let (requested_by, approved_by): (Uuid, Uuid) =
        sqlx::query_as("SELECT requested_by,approved_by FROM source_submissions WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        (requested_by, approved_by),
        (full.actor_id, full.actor_id),
        "submitted and approved as the member"
    );
    assert_eq!(audited("changes.submit").await?, 2);
    assert_eq!(audited("changes.approve").await?, 1);
    // The audit row ties the connection to the change it moved: the grant and its client,
    // the change and head the call named, and the Source operation its key derives.
    let trail = |label: &'static str, succeeded: bool| {
        let (pool, grant) = (pool.clone(), full.id.to_string());
        async move {
            AppResult::Ok(sqlx::query_scalar::<_, Value>("SELECT data FROM audit_events WHERE action='agent.operation' AND data->>'operation'=$1 AND data->>'grantId'=$2 AND (data->>'succeeded')::boolean=$3 ORDER BY created_at DESC, id DESC LIMIT 1")
                .bind(label).bind(grant).bind(succeeded).fetch_one(&pool).await?)
        }
    };
    let submit_trail = trail("changes.submit", true).await?;
    assert_eq!(
        submit_trail,
        json!({
            "grantId": full.id, "clientId": full.client_id, "operation": "changes.submit",
            "operationId": "path-1", "succeeded": true, "changeId": live, "headSha": head,
            "sourceOperationId": id, "resultChangeId": submission,
        }),
        "a submission's audit row names the thread's change and the submission it made"
    );
    assert_eq!(
        trail("changes.approve", true).await?,
        json!({
            "grantId": full.id, "clientId": full.client_id, "operation": "changes.approve",
            "operationId": "path-3", "succeeded": true, "changeId": submission, "headSha": head,
            "sourceOperationId": tools::change_operation("changes.approve", &full, "path-3"),
            "resultChangeId": submission,
        }),
        "an approval's audit row names the submission and the head it merged"
    );
    let refused_trail = trail("changes.approve", false).await?;
    assert_eq!(
        (&refused_trail["changeId"], &refused_trail["headSha"]),
        (&json!(submission), &json!("b".repeat(40))),
        "a refused approval is on record against its change too: {refused_trail}"
    );
    let worker = tokio::spawn(crate::source::run(state.clone()));
    let merged = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let change = path(&full, "read", format!("changes/{submission}")).await?;
            if change["state"] != "approved" {
                return anyhow::Ok(change);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    worker.abort();
    let merged = merged??;
    assert_eq!(
        (&merged["state"], &merged["mergeSha"]),
        (
            &json!("merged"),
            &json!(git(&bare, &["rev-parse", "main"])?)
        ),
        "{merged}"
    );
    // Rejecting needs Write Git, and keeps the thread's branch in Our Git at that head.
    let head = advance("third change")?;
    let refused = path(&reader, "update", step(&live, "rejection", "path-4", &head)).await?;
    assert_eq!(code(&refused), "forbidden", "{refused}");
    let rejected = path(&full, "update", step(&live, "rejection", "path-4", &head)).await?;
    assert_eq!(
        (&rejected["state"], &rejected["headSha"]),
        (&json!("rejected"), &json!(head)),
        "{rejected}"
    );
    assert_eq!(
        git(&bare, &["rev-parse", &branch])?,
        head,
        "the rejected branch stays in Our Git"
    );
    assert_eq!(audited("changes.reject").await?, 1);
    let reject_trail = trail("changes.reject", true).await?;
    assert_eq!(
        (
            &reject_trail["changeId"],
            &reject_trail["headSha"],
            &reject_trail["clientId"],
            &reject_trail["sourceOperationId"]
        ),
        (
            &json!(live),
            &json!(head),
            &json!(full.client_id),
            &json!(tools::change_operation("changes.reject", &full, "path-4"))
        ),
        "{reject_trail}"
    );
    daemon.kill().await?;
    Ok(())
}
