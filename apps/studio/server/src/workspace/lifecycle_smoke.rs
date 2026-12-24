//! Close, Reopen and follows-from against real Pg (decision 3b0dca1d): only the thread's owner or
//! a project admin may close or reopen, with a reason; Closed refuses a join; a stopped delivery
//! reads Closed (dropped) until reopened; Done reopens when a session joins but not on a comment.
use crate::{AppState, error::AppError};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_close_and_reopen_belong_to_the_owner_or_an_admin() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_lifecycle", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(180), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

async fn state(pool: sqlx::PgPool) -> anyhow::Result<AppState> {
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
            installation: "thread-lifecycle-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    })
}

async fn run(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    action: &str,
    payload: Value,
) -> Result<(), AppError> {
    super::execute_command(
        state,
        actor,
        thread,
        super::Command {
            operation_id: Uuid::new_v4().to_string(),
            expected_version: None,
            action: action.into(),
            payload,
        },
    )
    .await
    .map(|_| ())
}

/// Each listed thread's status, as the Threads list and MCP `read threads` give it.
async fn statuses(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> anyhow::Result<std::collections::HashMap<String, Value>> {
    let list = super::list_threads(state, actor, Some(org), Some(project)).await?;
    Ok(list
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["id"].as_str().unwrap().to_owned(),
                t["teamWork"]["attention"]["status"].clone(),
            )
        })
        .collect())
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = state(pool.clone()).await?;
    // admin bootstraps the organization (Admin); owner and other are Contributors.
    let (admin, owner, other, project) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let [record, next, stopped, github] = [(); 4].map(|_| Uuid::new_v4());
    let stopped_title = "Refresh the search index when documents change";
    let github_title = "Archive uploaded files before removing expired links";
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Admin'),($2,'Owner'),($3,'Other')")
        .bind(admin)
        .bind(owner)
        .bind(other)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, admin).await?;
    for member in [owner, other] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4()).bind(org).bind(member).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Lifecycle','lifecycle')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(admin).execute(&mut *tx).await?;
    for (thread, title) in [
        (record, "Checkout retries"),
        (next, "Checkout retries v2"),
        (stopped, stopped_title),
        (github, github_title),
    ] {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',false,$4)").bind(thread).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, owner)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'Brief.')")
            .bind(thread)
            .bind(title)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner'),($1,$3,'member')")
            .bind(thread)
            .bind(owner)
            .bind(other)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_participant(&mut tx, org, thread, admin, other, false)
            .await?;
    }
    // The stopped thread had a delivery that a member stopped.
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Lifecycle',$5,now()+interval '1 hour')")
        .bind(grant).bind(owner).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    for (thread, work_state, ended_by) in [
        (stopped, "stopped", Some("stopped")),
        (github, "running", None),
    ] {
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
            .bind(conversation).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(owner).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,ended_by) VALUES($1,$2,$3,$4,$5,$6,'start','fixture',$7,$8)")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant)
            .bind(work_state).bind(ended_by).execute(&mut *tx).await?;
    }
    tx.commit().await?;

    let head_ref = format!("system/{}-archive-uploads", &github.to_string()[..8]);
    let mut merge = pool.begin().await?;
    sqlx::query(
        "INSERT INTO source_review_operations(id,project_id,actor_id,change_id, \
         head_sha,base_sha,merge_method,stage,merge_sha,head_ref) \
         VALUES($1,$2,$3,'github:9:7','a','b','squash','merged','c',$4)",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(owner)
    .bind(&head_ref)
    .execute(&mut *merge)
    .await?;
    crate::team_work::end_merged_in_tx(
        &mut merge,
        project,
        crate::team_work::MergedChange::PullRequest(&head_ref),
    )
    .await?;
    merge.commit().await?;

    let github_match = || async {
        super::overlap::check(&state, other, org, project, github_title, None)
            .await
            .join()
            .map(|candidate| (candidate.thread, candidate.finished))
    };
    assert_eq!(github_match().await, Some((github, true)));
    run(&state, other, github, "join", json!({})).await?;
    assert_eq!(github_match().await, Some((github, false)));

    // Close: a participant who is not the owner is refused; the owner closes with a reason.
    let refused = run(&state, other, record, "close", json!({"reason":"finished"})).await;
    assert!(
        matches!(refused, Err(AppError::ForbiddenBecause(_))),
        "{refused:?}"
    );
    assert!(matches!(
        run(&state, owner, record, "close", json!({"reason":"maybe"})).await,
        Err(AppError::Invalid(_))
    ));
    run(
        &state,
        owner,
        record,
        "close",
        json!({"reason":"replaced","replacedBy":next,"note":"Folded into v2"}),
    )
    .await?;
    let read = statuses(&state, other, org, project).await?;
    assert_eq!(read[&record.to_string()]["key"], "closed", "{read:?}");
    assert_eq!(
        read[&record.to_string()]["detail"],
        "Replaced by “Checkout retries v2”: Folded into v2"
    );
    assert_eq!(read[&record.to_string()]["closed"]["byName"], "Owner");
    assert!(
        super::overlap::candidates(&pool, org, project, None, None)
            .await?
            .iter()
            .all(|candidate| candidate.thread != record)
    );
    // The replacing thread follows from the closed one, on the thread read too.
    let detail = super::project_thread(&state, other, next).await?;
    assert_eq!(detail["followsFrom"]["id"], json!(record));
    assert_eq!(detail["followsFrom"]["title"], "Checkout retries");
    assert_eq!(detail["closure"]["canClose"], false);
    assert_eq!(
        super::project_thread(&state, owner, next).await?["closure"]["canClose"],
        true
    );
    // The Threads list offers Close and Reopen from the same fact, on the row.
    let listed = super::list_threads(&state, owner, Some(org), Some(project)).await?;
    let row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == json!(record))
        .unwrap();
    assert_eq!(row["closure"]["canClose"], true);
    let others = super::list_threads(&state, other, Some(org), Some(project)).await?;
    let other_row = others
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == json!(record))
        .unwrap();
    assert_eq!(other_row["closure"]["canClose"], false);
    // The Threads list offers Close and Reopen from the same fact, on the row.
    let listed = super::list_threads(&state, owner, Some(org), Some(project)).await?;
    let row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == json!(record))
        .unwrap();
    assert_eq!(row["closure"]["canClose"], true);
    let others = super::list_threads(&state, other, Some(org), Some(project)).await?;
    let other_row = others
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == json!(record))
        .unwrap();
    assert_eq!(other_row["closure"]["canClose"], false);
    // Closing again is refused, and so is joining: new work starts a new thread.
    assert!(matches!(
        run(&state, owner, record, "close", json!({"reason":"dropped"})).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        run(&state, other, record, "join", json!({})).await,
        Err(AppError::Conflict(_))
    ));
    // Reopen: the participant is refused; an admin who is not on the thread may, with a reason.
    assert!(matches!(
        run(
            &state,
            other,
            record,
            "reopen",
            json!({"reason":"More to do"})
        )
        .await,
        Err(AppError::ForbiddenBecause(_))
    ));
    assert!(matches!(
        run(&state, admin, record, "reopen", json!({})).await,
        Err(AppError::Invalid(_))
    ));
    run(
        &state,
        admin,
        record,
        "reopen",
        json!({"reason":"More to do"}),
    )
    .await?;
    assert_ne!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "closed"
    );
    assert!(matches!(
        run(&state, admin, record, "reopen", json!({"reason":"Again"})).await,
        Err(AppError::Conflict(_))
    ));

    // Done reopens on a session joining, not on a comment, and returns when it closes out.
    run(&state, owner, record, "finish", json!({})).await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "done"
    );
    run(
        &state,
        other,
        record,
        "comment",
        json!({"text":"Thanks, looks good."}),
    )
    .await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "done"
    );
    run(&state, other, record, "join", json!({"branch":"other/fix"})).await?;
    let joined = statuses(&state, other, org, project).await?;
    assert_eq!(
        joined[&record.to_string()]["key"],
        "in_progress",
        "{joined:?}"
    );
    run(&state, other, record, "finish", json!({})).await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "done"
    );

    // A joined session stops counting once the change it raised after joining merges: Done again
    // with no close-out (thread 87f0cfe2 read In progress for a join after both changes merged).
    run(
        &state,
        other,
        record,
        "join",
        json!({"branch":"other/polish"}),
    )
    .await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "in_progress"
    );
    let (change, repository) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'lifecycle','our-git','token','lifecycle','organization',$2,'lifecycle','lifecycle','lifecycle','active')")
        .bind(repository).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/lifecycle','main',true)")
        .bind(repository).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,source_branch,state,created_at) VALUES($1,$2,$3,$4,'a','b','c',$5,'other/polish','pending',now()+interval '1 second')")
        .bind(change).bind(project).bind(record).bind(repository).bind(other).execute(&pool).await?;
    assert_ne!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "done"
    );
    sqlx::query("UPDATE source_submissions SET state='merged' WHERE id=$1")
        .bind(change)
        .execute(&pool)
        .await?;
    let settled = statuses(&state, other, org, project).await?;
    assert_eq!(settled[&record.to_string()]["key"], "done", "{settled:?}");

    // A proposal published after the finish reopens the thread. A question does too.
    // A change raised after Close does not: Closed stays Closed.
    let (revision, document) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,'lifecycle-proposal','fixture','{}')")
        .bind(project).bind(revision).bind(owner).execute(&pool).await?;
    sqlx::query("INSERT INTO knowledge_file_proposals(thread_id,file_id,revision,project_id) VALUES($1,$2,$3,$4)")
        .bind(record).bind(document).bind(revision).bind(project).execute(&pool).await?;
    let proposed = statuses(&state, other, org, project).await?;
    assert_ne!(
        proposed[&record.to_string()]["key"],
        "done",
        "a proposal should reopen a Done thread: {proposed:?}"
    );
    sqlx::query("DELETE FROM knowledge_file_proposals WHERE thread_id=$1")
        .bind(record)
        .execute(&pool)
        .await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "done"
    );
    sqlx::query("INSERT INTO workspace_questions(id,thread_id,text,assignee_id) VALUES($1,$2,'Which region ships first?',$3)")
        .bind(Uuid::new_v4()).bind(record).bind(owner).execute(&pool).await?;
    let asked = statuses(&state, other, org, project).await?;
    assert_ne!(
        asked[&record.to_string()]["key"],
        "done",
        "a question should reopen a Done thread: {asked:?}"
    );
    sqlx::query("DELETE FROM workspace_questions WHERE thread_id=$1")
        .bind(record)
        .execute(&pool)
        .await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&record.to_string()]["key"],
        "done"
    );
    run(
        &state,
        owner,
        record,
        "close",
        json!({"reason":"dropped","note":"Parked"}),
    )
    .await?;
    let held = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,source_branch,state) VALUES($1,$2,$3,$4,'a','e','f',$5,'other/later','pending')")
        .bind(held).bind(project).bind(record).bind(repository).bind(other).execute(&pool).await?;
    let closed = statuses(&state, other, org, project).await?;
    assert_eq!(
        closed[&record.to_string()]["key"],
        "closed",
        "a change on a Closed thread leaves it Closed: {closed:?}"
    );
    sqlx::query("DELETE FROM source_submissions WHERE id=$1")
        .bind(held)
        .execute(&pool)
        .await?;
    run(
        &state,
        owner,
        record,
        "reopen",
        json!({"reason":"Continuing"}),
    )
    .await?;
    run(&state, owner, record, "finish", json!({})).await?;

    // A stopped delivery reads Closed (dropped), refuses a join, and reopens for its owner.
    let stopped_candidate = || async {
        Ok::<_, AppError>(
            super::overlap::candidates(&pool, org, project, None, None)
                .await?
                .into_iter()
                .find(|candidate| candidate.thread == stopped),
        )
    };
    let merged_change = Uuid::new_v4();
    let mut merge = pool.begin().await?;
    sqlx::query("UPDATE team_work SET state='running',ended_by=NULL WHERE thread_id=$1")
        .bind(stopped)
        .execute(&mut *merge)
        .await?;
    sqlx::query(
        "INSERT INTO source_submissions(id,project_id,thread_id,repository_id, \
         base_sha,head_sha,tree_sha,requested_by,state,merge_sha) \
         VALUES($1,$2,$3,$4,'a','index-head','index-tree',$5,'merged','index-merge')",
    )
    .bind(merged_change)
    .bind(project)
    .bind(stopped)
    .bind(repository)
    .bind(owner)
    .execute(&mut *merge)
    .await?;
    crate::team_work::end_merged_in_tx(
        &mut merge,
        project,
        crate::team_work::MergedChange::Submission(stopped),
    )
    .await?;
    merge.commit().await?;
    sqlx::query(
        "INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id,wait_for_answer)
         VALUES($1,$2,'before-stop','Which index?',$3,true)",
    )
    .bind(Uuid::new_v4())
    .bind(stopped)
    .bind(owner)
    .execute(&pool)
    .await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&stopped.to_string()]["key"],
        "done",
        "the Threads list must read the stopped delivery's question as withdrawn, as overlap does"
    );
    let found = super::overlap::check(&state, other, org, project, stopped_title, None).await;
    assert!(found.overlaps.is_empty(), "{:?}", found.json());
    assert_eq!(
        found
            .join()
            .map(|candidate| (candidate.thread, candidate.finished)),
        Some((stopped, true)),
        "the merge-ended thread must be related and joinable: {:?}",
        found.json()
    );
    run(
        &state,
        owner,
        stopped,
        "close",
        json!({"reason":"finished"}),
    )
    .await?;
    assert!(stopped_candidate().await?.is_none());
    run(
        &state,
        owner,
        stopped,
        "reopen",
        json!({"reason":"Continuing the merged work"}),
    )
    .await?;
    let reopened_after_merge = stopped_candidate().await?.map(|candidate| candidate.state);
    sqlx::query("DELETE FROM source_submissions WHERE id=$1")
        .bind(merged_change)
        .execute(&pool)
        .await?;
    sqlx::query(
        "UPDATE team_work SET ended_by='stopped',updated_at=clock_timestamp() WHERE thread_id=$1",
    )
    .bind(stopped)
    .execute(&pool)
    .await?;

    let read = statuses(&state, other, org, project).await?;
    assert_eq!(read[&stopped.to_string()]["key"], "closed");
    assert_eq!(read[&stopped.to_string()]["closed"]["reason"], "dropped");
    assert!(stopped_candidate().await?.is_none());
    assert!(matches!(
        run(&state, other, stopped, "join", json!({})).await,
        Err(AppError::Conflict(_))
    ));
    run(
        &state,
        owner,
        stopped,
        "reopen",
        json!({"reason":"Picking it back up"}),
    )
    .await?;
    assert_ne!(
        statuses(&state, other, org, project).await?[&stopped.to_string()]["key"],
        "closed"
    );
    let reopened = stopped_candidate()
        .await?
        .expect("a reopened thread must be an overlap candidate");
    assert_eq!(reopened.state, "open");
    assert!(!reopened.finished);
    let delivery_state: String =
        sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(stopped)
            .fetch_one(&pool)
            .await?;
    assert_eq!(delivery_state, "stopped");
    run(&state, other, stopped, "join", json!({})).await?;
    let rejoined = stopped_candidate()
        .await?
        .expect("a joined reopened thread must remain an overlap candidate");
    assert_eq!(rejoined.state, "in progress in a local session");

    let merge_follow_up = |branch, head| {
        sqlx::query(
            "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,source_branch,state) \
             VALUES($1,$2,$3,$4,'a',$5,'h',$6,$7,'merged')",
        )
        .bind(Uuid::new_v4())
        .bind(project)
        .bind(stopped)
        .bind(repository)
        .bind(head)
        .bind(other)
        .bind(branch)
        .execute(&pool)
    };
    merge_follow_up("other/follow-up", "g").await?;
    assert_eq!(
        statuses(&state, other, org, project).await?[&stopped.to_string()]["key"],
        "done",
        "a reopened stopped delivery must read done once its follow-up change merges"
    );
    let settled_follow_up = stopped_candidate().await?.expect("settled candidate");
    assert_eq!(
        (
            reopened_after_merge.as_deref(),
            settled_follow_up.state.as_str(),
            settled_follow_up.finished,
        ),
        (
            Some("open"),
            "finished: every change on it is settled",
            true
        ),
    );

    for (actor, action, payload) in [
        (
            other,
            "finish",
            json!({"reason":"Another follow-up is coming"}),
        ),
        (owner, "close", json!({"reason":"dropped"})),
        (
            owner,
            "reopen",
            json!({"reason":"Continuing the follow-up"}),
        ),
    ] {
        run(&state, actor, stopped, action, payload).await?;
    }
    merge_follow_up("other/next-follow-up", "i").await?;
    let more_coming_status =
        statuses(&state, other, org, project).await?[&stopped.to_string()].clone();
    assert_eq!(more_coming_status["key"], "in_progress");
    assert_eq!(
        more_coming_status["detail"],
        "More coming: Another follow-up is coming"
    );
    assert!(
        !stopped_candidate()
            .await?
            .expect("reopened candidate")
            .finished,
        "a more-coming closeout before Reopen must keep a merged follow-up active"
    );

    // Follows from: set by hand, refused for the thread itself.
    assert!(matches!(
        run(
            &state,
            owner,
            stopped,
            "follow",
            json!({"threadId":stopped})
        )
        .await,
        Err(AppError::Invalid(_))
    ));
    run(&state, owner, stopped, "follow", json!({"threadId":record})).await?;
    assert_eq!(
        super::project_thread(&state, other, stopped).await?["followsFrom"]["id"],
        json!(record)
    );
    run(&state, other, stopped, "finish", json!({})).await?;
    sqlx::query("UPDATE team_work SET updated_at=clock_timestamp() WHERE thread_id=$1")
        .bind(stopped)
        .execute(&pool)
        .await?;
    assert!(stopped_candidate().await?.is_none());
    run(
        &state,
        owner,
        stopped,
        "reopen",
        json!({"reason":"A follow-up came in"}),
    )
    .await?;
    let resumed = stopped_candidate().await?.expect("reopened candidate");
    assert_eq!(resumed.sessions, rejoined.sessions);

    run(&state, other, stopped, "finish", json!({})).await?;
    let finished = stopped_candidate().await?.expect("finished candidate");
    assert_eq!(
        (
            (resumed.state.as_str(), resumed.finished),
            (finished.state.as_str(), finished.finished),
        ),
        (("in progress in a local session", false), ("Done", true))
    );
    let question = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO workspace_questions(id,thread_id,text,assignee_id)
         VALUES($1,$2,'Which index should we use?',$3)",
    )
    .bind(question)
    .bind(stopped)
    .bind(owner)
    .execute(&pool)
    .await?;
    let asked = stopped_candidate()
        .await?
        .expect("question reopens the thread");
    assert_eq!((asked.state.as_str(), asked.finished), ("open", false));
    sqlx::query("DELETE FROM workspace_questions WHERE id=$1")
        .bind(question)
        .execute(&pool)
        .await?;
    run(
        &state,
        other,
        stopped,
        "join",
        json!({"branch":"other/new-follow-up"}),
    )
    .await?;
    let active = super::overlap::check(&state, other, org, project, stopped_title, None)
        .await
        .json();
    assert_eq!(
        active["overlaps"][0]["state"], "in progress in a local session",
        "{active}"
    );
    assert!(
        active["notice"].as_str().is_some_and(|notice| {
            notice.contains("in progress in a local session") && !notice.contains(", Done")
        }),
        "{active}"
    );

    // Closing a thread whose delivery still runs stops that delivery, as cancellation does.
    sqlx::query("UPDATE team_work SET state='running',ended_by=NULL WHERE thread_id=$1")
        .bind(stopped)
        .execute(&pool)
        .await?;
    run(&state, owner, stopped, "close", json!({"reason":"dropped"})).await?;
    let (work, ended_by): (String, Option<String>) =
        sqlx::query_as("SELECT state,ended_by FROM team_work WHERE thread_id=$1")
            .bind(stopped)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        (work.as_str(), ended_by.as_deref()),
        ("stopped", Some("stopped"))
    );
    let stop_entry: Option<String> = sqlx::query_scalar(
        "SELECT data->>'reason' FROM thread_activity WHERE thread_id=$1 AND kind='outcome' AND data->>'state'='stopped' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(stopped)
    .fetch_optional(&pool)
    .await?
    .flatten();
    assert_eq!(stop_entry.as_deref(), Some("The thread was closed"));
    assert_eq!(
        statuses(&state, other, org, project).await?[&stopped.to_string()]["key"],
        "closed"
    );

    // Done hides on rejoin for every finished thread, not only a reopened stopped delivery.
    for (delivery, title) in [
        (false, "Rotate webhook signing secrets every night"),
        (true, "Compress exported audit logs before upload"),
    ] {
        let thread = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',false,$4)").bind(thread).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, owner)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'Brief.')")
            .bind(thread)
            .bind(title)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner'),($1,$3,'member')")
            .bind(thread)
            .bind(owner)
            .bind(other)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_participant(&mut tx, org, thread, admin, other, false)
            .await?;
        if delivery {
            let conversation = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                .bind(conversation).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(conversation).bind(org).bind(thread).bind(project).bind(owner).bind(thread.to_string()).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','completed')")
                .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant)
                .execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let candidate = || async {
            Ok::<_, AppError>(
                super::overlap::candidates(&pool, org, project, None, None)
                    .await?
                    .into_iter()
                    .find(|candidate| candidate.thread == thread),
            )
        };
        run(&state, owner, thread, "finish", json!({})).await?;
        let done = candidate().await?.expect("done candidate");
        assert_eq!((done.state.as_str(), done.finished), ("Done", true));
        run(
            &state,
            other,
            thread,
            "join",
            json!({"branch":"other/rejoin"}),
        )
        .await?;
        let rejoined = candidate().await?.expect("rejoined candidate");
        assert_eq!(
            (rejoined.state.as_str(), rejoined.finished),
            ("in progress in a local session", false),
            "delivery: {delivery}"
        );
        let found = super::overlap::check(&state, other, org, project, title, None)
            .await
            .json();
        assert!(
            found["notice"].as_str().is_some_and(|notice| {
                notice.contains("in progress in a local session") && !notice.contains(", Done")
            }),
            "delivery: {delivery}: {found}"
        );
        if delivery {
            // An unanswered question on a delivery that is not stopped keeps the thread unfinished.
            sqlx::query("DELETE FROM thread_activity WHERE thread_id=$1 AND kind='joined'")
                .bind(thread)
                .execute(&pool)
                .await?;
            assert!(candidate().await?.expect("settled again").finished);
            sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id,wait_for_answer) VALUES($1,$2,'running','Which queue?',$3,true)")
                .bind(Uuid::new_v4()).bind(thread).bind(owner).execute(&pool).await?;
            assert!(!candidate().await?.expect("asked candidate").finished);
            sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
                .bind(thread)
                .execute(&pool)
                .await?;
            assert!(!candidate().await?.expect("running candidate").finished);
        }
    }

    // Chief's default list is the newest 100. A search by brief still finds an older Done thread.
    let ancient = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id,updated_at) VALUES($1,$2,$3,$3,'thread',false,$4,now()-interval '400 days')")
        .bind(ancient).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, ancient, owner)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Old lighthouse','The ancient lighthouse keeper brief.')")
        .bind(ancient).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
    )
    .bind(ancient)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    for n in 0..100 {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',false,$4)")
            .bind(id).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, id, owner)
            .await?;
        sqlx::query(
            "INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'A filler thread.')",
        )
        .bind(id)
        .bind(format!("Filler {n}"))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
        )
        .bind(id)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let context = crate::intelligence::ExecutionContext {
        organization_id: org,
        actor_id: owner,
        initiating_actor_id: owner,
        conversation_id: None,
        audience: vec![owner],
        project_id: Some(project),
        resource_id: None,
        policy_revision: 0,
        external_grant_id: None,
        capabilities: vec![],
    };
    let found =
        crate::intelligence::workspace::thread_ids(&state, &context, Some("lighthouse")).await?;
    assert_eq!(found, vec![ancient], "{found:?}");
    let newest = crate::intelligence::workspace::thread_ids(&state, &context, None).await?;
    assert_eq!(newest.len(), 100, "{newest:?}");
    assert!(!newest.contains(&ancient));

    // Auto-Done for settled record threads (amended scope 2fee758d):
    // 1. Record thread with a merged change and NO completion event reads Done.
    // 2. "More coming, because X" holds it in In progress with detail "More coming: X", and a
    //    no-body completion returns it to Done.
    // 3. Joining after a merge (with no completion event) reopens it to In progress, and raising
    //    + merging the new branch returns it to Done automatically.
    // 4. A zero-change record thread with no completion stays In progress while active and reads
    //    Idle after 24 quiet hours (never Done automatically).
    let (auto_done, zero_change) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    for (thread, title) in [
        (auto_done, "Auto-done record thread"),
        (zero_change, "Zero-change research thread"),
    ] {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',false,$4)")
            .bind(thread).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, owner)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'Brief.')")
            .bind(thread)
            .bind(title)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner'),($1,$3,'member')")
            .bind(thread)
            .bind(owner)
            .bind(other)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_participant(&mut tx, org, thread, admin, other, false)
            .await?;
    }
    tx.commit().await?;

    // Zero-change record thread with activity and no completion: In progress, then Idle after 24h.
    run(
        &state,
        owner,
        zero_change,
        "comment",
        json!({"text":"Still researching."}),
    )
    .await?;
    let zero_active = super::project_thread(&state, other, zero_change).await?;
    assert_eq!(
        zero_active["teamWork"]["attention"]["status"]["key"], "in_progress",
        "{zero_active:?}"
    );
    sqlx::query("UPDATE resources SET updated_at=now()-interval '30 hours' WHERE id=$1")
        .bind(zero_change)
        .execute(&pool)
        .await?;
    sqlx::query(
        "UPDATE thread_activity SET created_at=now()-interval '30 hours' WHERE thread_id=$1",
    )
    .bind(zero_change)
    .execute(&pool)
    .await?;
    let zero_idle = super::project_thread(&state, other, zero_change).await?;
    assert_eq!(
        zero_idle["teamWork"]["attention"]["status"]["key"], "idle",
        "{zero_idle:?}"
    );

    // Record thread with a merged change and NO completion event -> Done.
    let first_change = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,source_branch,state,created_at,updated_at) VALUES($1,$2,$3,$4,'a','b','c',$5,'owner/part-1','merged',now()-interval '10 seconds',now()-interval '5 seconds')")
        .bind(first_change).bind(project).bind(auto_done).bind(repository).bind(owner).execute(&pool).await?;
    let auto = super::project_thread(&state, other, auto_done).await?;
    assert_eq!(
        auto["teamWork"]["attention"]["status"]["key"], "done",
        "settled record thread with no close-out should read Done: {auto:?}"
    );

    // New local session joins after the merge (still NO completion row) -> reopens to In progress.
    run(
        &state,
        other,
        auto_done,
        "join",
        json!({"branch":"other/part-2"}),
    )
    .await?;
    let reopened = super::project_thread(&state, other, auto_done).await?;
    assert_eq!(
        reopened["teamWork"]["attention"]["status"]["key"], "in_progress",
        "joining after a merge should reopen to In progress: {reopened:?}"
    );

    // New branch is raised and merged (still NO completion row) -> returns to Done.
    let second_change = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,source_branch,state,created_at,updated_at) VALUES($1,$2,$3,$4,'b','d','e',$5,'other/part-2','pending',now()+interval '1 second',now()+interval '1 second')")
        .bind(second_change).bind(project).bind(auto_done).bind(repository).bind(other).execute(&pool).await?;
    // The author waits for review. The administrator can act on the change.
    assert_eq!(
        super::project_thread(&state, other, auto_done).await?["teamWork"]["attention"]["status"]["key"],
        "waiting"
    );
    assert_eq!(
        super::project_thread(&state, admin, auto_done).await?["teamWork"]["attention"]["status"]["key"],
        "needs_you"
    );
    sqlx::query("UPDATE source_submissions SET state='merged',updated_at=now()+interval '2 seconds' WHERE id=$1")
        .bind(second_change)
        .execute(&pool)
        .await?;
    let settled_again = super::project_thread(&state, other, auto_done).await?;
    assert_eq!(
        settled_again["teamWork"]["attention"]["status"]["key"], "done",
        "merging the joined session's branch should return to Done with no close-out: {settled_again:?}"
    );

    // "More coming, because X" holds a settled record thread in In progress with detail "More coming: X".
    run(
        &state,
        owner,
        auto_done,
        "finish",
        json!({"reason":"follow-up migration lands next"}),
    )
    .await?;
    let holding = super::project_thread(&state, other, auto_done).await?;
    assert_eq!(
        holding["teamWork"]["attention"]["status"]["key"], "in_progress",
        "{holding:?}"
    );
    assert_eq!(
        holding["teamWork"]["attention"]["status"]["detail"],
        "More coming: follow-up migration lands next"
    );
    run(&state, owner, auto_done, "finish", json!({})).await?;
    assert_eq!(
        super::project_thread(&state, other, auto_done).await?["teamWork"]["attention"]["status"]["key"],
        "done"
    );
    Ok(())
}
