//! PostgreSQL contract: what a delegated thread reads as waiting for.
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_delegated_thread_explains_its_wait() -> anyhow::Result<()> {
    // Exercise a deployment where the starter must supply the coding subscription.
    // SAFETY: the database runner gives this test its own process.
    unsafe { std::env::set_var("STUDIO_HOSTED_CODING", "0") };
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("attention", |pool| exercise(pool, url)).await
}

/// What a thread's status reads once its change merged: the attention and the status row
/// the thread list shows for it.
fn merged_status() -> Value {
    json!({
        "stage":"Merged","state":"Done","waitingFor":null,"progressBeforeMerge":true,
        "key":"done",
        "status":{"key":"done","label":"Done","detail":null,"waitingOn":null,"action":null,"closed":null},
    })
}

async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "attention-contract".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Attention contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Attention','attention')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let (thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
    // Delegated work keeps the discovery phase.
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Delegated','Contract')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'delegated scope')")
        .bind(Uuid::new_v4())
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    minion::place_in_tx(&mut tx, thread).await?;
    tx.commit().await?;

    // Without the starter's coding subscription, the starter must act.
    let status = super::status(&state, actor, org, thread).await?;
    assert_eq!(status["attention"]["state"], "Needs you", "{status}");
    assert_eq!(
        status["attention"]["waitingFor"]["kind"],
        "coding_subscription"
    );
    assert_eq!(status["attention"]["waitingFor"]["actorId"], json!(actor));
    // It says what is missing and the one step: ask the agent in the chat.
    let message = status["attention"]["waitingFor"]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.contains("no coding subscription connected")
            && message.contains("agent in the chat"),
        "{message}"
    );
    let view = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(view["stage"], "Connect a coding subscription", "{view}");
    assert_eq!(view["teamWork"]["activity"]["kind"], "waiting", "{view}");
    assert_eq!(
        view["teamWork"]["activity"]["reason"],
        "coding_subscription"
    );
    assert_eq!(
        view["teamWork"]["activity"]["execution"]["conversationId"],
        json!(conversation)
    );
    assert!(
        view["teamWork"]["activity"]["observedAt"]
            .as_str()
            .is_some()
    );
    let listed = crate::workspace::list_threads(&state, actor, Some(org), Some(project)).await?;
    let summary = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(thread))
        .unwrap();
    for key in ["kind", "reason", "execution"] {
        assert_eq!(
            summary["teamWork"]["activity"][key], view["teamWork"]["activity"][key],
            "{key}"
        );
    }

    // A subscription connected in Settings → Personal → Inference counts, without the legacy row.
    // This database test runs alone in the repository's existing test runner.
    unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "attention-contract") };
    let connection = "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'attention-contract','claude-code','subscription','claude-code','personal',$2,$2,'Claude',$3,'claude-subscription','active',true)";
    // Another member's personal connection does not count for this starter.
    let member = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(member)
        .execute(&pool)
        .await?;
    sqlx::query(connection)
        .bind(Uuid::new_v4())
        .bind(member)
        .bind("other-claude")
        .execute(&pool)
        .await?;
    let status = super::status(&state, actor, org, thread).await?;
    assert_eq!(
        status["attention"]["waitingFor"]["kind"],
        "coding_subscription"
    );
    sqlx::query(connection)
        .bind(Uuid::new_v4())
        .bind(actor)
        .bind("my-claude")
        .execute(&pool)
        .await?;
    let status = super::status(&state, actor, org, thread).await?;
    assert_ne!(
        status["attention"]["waitingFor"]["kind"], "coding_subscription",
        "{status}"
    );

    // Queued work waiting on its environment is in progress, not "Needs you".
    let view = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(view["state"], "Working", "{view}");
    assert_eq!(view["stage"], "Execution in progress");
    let waiting = &view["teamWork"]["attention"]["waitingFor"];
    assert_eq!(waiting["kind"], "environment");
    assert_eq!(waiting["phase"], "requested");
    assert_eq!(waiting["actionRequired"], false);

    // Only a binding for this environment's generation and sandbox proves execution.
    sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='active',generation=2,sandbox_id='activity-current',sandbox_name='activity',route_url='http://127.0.0.1:1/',wake_requested_at=NULL WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,2,'activity-current','activity','http://127.0.0.1:1/')")
        .bind(binding).bind(thread).execute(&pool).await?;
    for (generation, sandbox, binding_state, kind, reason) in [
        (2_i64, "activity-current", "active", "active", "running"),
        (
            1,
            "activity-current",
            "active",
            "unknown",
            "unconfirmed_execution",
        ),
        (
            2,
            "activity-other",
            "active",
            "unknown",
            "unconfirmed_execution",
        ),
        (
            2,
            "activity-current",
            "revoked",
            "unknown",
            "unconfirmed_execution",
        ),
    ] {
        sqlx::query(
            "UPDATE team_delivery_bindings SET generation=$2,sandbox_id=$3,state=$4 WHERE id=$1",
        )
        .bind(binding)
        .bind(generation)
        .bind(sandbox)
        .bind(binding_state)
        .execute(&pool)
        .await?;
        assert_activity(&state, actor, org, project, thread, kind, reason).await?;
    }

    // Only the active session's own generation counts. Harness indexes restart per generation, so
    // an ended generation bound to the same session id, with later events at higher indexes, never
    // stops current work; a later start in the current generation resumes it.
    sqlx::query("UPDATE team_delivery_bindings SET generation=2,sandbox_id='activity-current',state='active' WHERE id=$1")
        .bind(binding).execute(&pool).await?;
    sqlx::query("UPDATE agent_conversations SET harness_session_id='session-current' WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state,ended_reason) VALUES($1,1,'session-current','ended','replaced'),($1,2,'session-current','active',NULL)")
        .bind(conversation).execute(&pool).await?;
    let turn = |generation: i64, index: i64, kind: &'static str| {
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,$2,$3,jsonb_build_object('type',$4::text))")
            .bind(conversation).bind(generation).bind(index).bind(kind)
    };
    turn(1, 99, "turn.failed").execute(&pool).await?;
    assert_activity(&state, actor, org, project, thread, "active", "running").await?;
    turn(2, 0, "turn.started").execute(&pool).await?;
    assert_activity(&state, actor, org, project, thread, "active", "running").await?;
    turn(2, 1, "turn.failed").execute(&pool).await?;
    assert_activity(
        &state,
        actor,
        org,
        project,
        thread,
        "waiting",
        "failed_turn",
    )
    .await?;
    turn(2, 2, "turn.started").execute(&pool).await?;
    assert_activity(&state, actor, org, project, thread, "active", "running").await?;
    // An inactive session's later events say nothing either.
    sqlx::query("UPDATE conversation_sessions SET state='ended',ended_reason='replaced' WHERE conversation_id=$1 AND generation=2")
        .bind(conversation).execute(&pool).await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,3,'session-current','active')")
        .bind(conversation).execute(&pool).await?;
    turn(2, 3, "turn.failed").execute(&pool).await?;
    assert_activity(&state, actor, org, project, thread, "active", "running").await?;
    // The scenarios below run before any harness session is bound.
    sqlx::query("UPDATE agent_conversations SET harness_session_id=NULL WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;

    // A stale shared workspace and a retained preview cannot wake suspended work.
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id) VALUES($1,$2,'active',9,'stale-workspace')")
        .bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,9,'stale-workspace','stale','http://127.0.0.1:1/')")
        .bind(Uuid::new_v4()).bind(project).execute(&pool).await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='suspended',last_preview_at=now(),wake_requested_at=NULL WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    for kept_preview in [false, true] {
        sqlx::query("UPDATE team_delivery_bindings SET state='active',preview_ports=CASE WHEN $2 THEN '{3000}'::bigint[] ELSE '{}'::bigint[] END WHERE id=$1")
            .bind(binding).bind(kept_preview).execute(&pool).await?;
        assert_activity(&state, actor, org, project, thread, "asleep", "suspended").await?;
    }

    // Retrying the same delivery is a new execution even before a supervisor exists.
    let mut previous = Value::Null;
    for (operation, seconds) in [("activity-retry-one", 1_i32), ("activity-retry-two", 2)] {
        sqlx::query("INSERT INTO team_delivery_retries(thread_id,actor_id,operation_id,delivery_id,grant_id,created_at) SELECT $1,$2,$3,id,$4,now()+make_interval(secs=>$5) FROM team_deliveries WHERE thread_id=$1 LIMIT 1")
            .bind(thread).bind(actor).bind(operation).bind(grant).bind(seconds as f64).execute(&pool).await?;
        let status = super::status(&state, actor, org, thread).await?;
        let execution = &status["activity"]["execution"];
        assert_eq!(execution["conversationId"], json!(conversation));
        assert_eq!(execution["sessionId"], Value::Null);
        assert_eq!(execution["generation"], 2);
        // An opaque key: stable and distinct per retry, without the member's id or operation id.
        let retry = execution["retryId"].as_str().expect("retry key");
        assert!(
            !retry.contains(&actor.to_string()) && !retry.contains(operation),
            "{retry}"
        );
        assert_ne!(execution["retryId"], previous);
        previous = execution["retryId"].clone();
        let detail = crate::workspace::project_thread(&state, actor, thread).await?;
        assert_eq!(detail["teamWork"]["activity"]["execution"], *execution);
        let list = crate::workspace::list_threads(&state, actor, Some(org), Some(project)).await?;
        let summary = list
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(thread))
            .unwrap();
        assert_eq!(summary["teamWork"]["activity"]["execution"], *execution);
    }
    sqlx::query("DELETE FROM team_delivery_retries WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='queued' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_deliveries SET state='queued' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='requested',generation=0,sandbox_id=NULL,last_preview_at=NULL WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;

    // An open question names its text and respondent, and wins.
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask','Which region should this ship to?',$3)")
        .bind(Uuid::new_v4()).bind(thread).bind(actor).execute(&pool).await?;
    sqlx::query("UPDATE team_work SET state='waiting' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let status = super::status(&state, actor, org, thread).await?;
    let waiting = &status["attention"]["waitingFor"];
    assert_eq!(waiting["kind"], "question");
    assert_eq!(waiting["message"], "Which region should this ship to?");
    assert_eq!(waiting["respondentId"], json!(actor));
    assert_eq!(status["attention"]["state"], "Needs you");
    // Another viewer sees the wait without being told it needs them.
    let other = projections_in_tx(&mut *pool.acquire().await?, &[thread], Uuid::new_v4())
        .await?
        .0
        .remove(&thread)
        .expect("team work");
    assert_eq!(other["state"], "Working");
    assert_eq!(other["stage"], "Waiting for an answer");

    // Once answered, the proposals brought to the thread wait for anyone who may decide, by ID.
    sqlx::query(
        "UPDATE team_questions SET answer='EU',answered_by=$2,answered_at=now() WHERE thread_id=$1",
    )
    .bind(thread)
    .bind(actor)
    .execute(&pool)
    .await?;
    let revision = Uuid::new_v4();
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,'attention-proposals','fixture','{}')")
        .bind(project).bind(revision).bind(actor).execute(&pool).await?;
    let mut documents = [Uuid::new_v4(), Uuid::new_v4()];
    for document in documents {
        sqlx::query("INSERT INTO knowledge_file_proposals(thread_id,file_id,revision,project_id) VALUES($1,$2,$3,$4)")
            .bind(thread).bind(document).bind(revision).bind(project).execute(&pool).await?;
    }
    documents.sort();
    let status = super::status(&state, actor, org, thread).await?;
    let waiting = &status["attention"]["waitingFor"];
    assert_eq!(waiting["kind"], "knowledge_acceptance", "{status}");
    assert_eq!(waiting["count"], 2);
    assert_eq!(waiting["documentIds"], json!(documents));
    assert_eq!(status["attention"]["state"], "Needs you");

    // Failed work asks for a retry while its change is not merged: nothing submitted, then
    // a submission that waits for its review.
    sqlx::query("DELETE FROM knowledge_file_proposals WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='failed',progress='Delivery execution failed: the model budget is used up.' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let failed = |status: &Value| {
        let attention = &status["attention"];
        assert_eq!(attention["stage"], "Execution failed", "{status}");
        assert_eq!(attention["state"], "Needs you", "{status}");
        assert_eq!(attention["waitingFor"]["kind"], "failed", "{status}");
    };
    failed(&super::status(&state, actor, org, thread).await?);
    let (repository, submission) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'attention-contract','our-git','token','attention','organization',$2,'attention','attention','attention','active')")
        .bind(repository).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/attention','main',true)")
        .bind(repository).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,'a','b','c',$5)")
        .bind(submission).bind(project).bind(thread).bind(repository).bind(actor).execute(&pool).await?;
    failed(&super::status(&state, actor, org, thread).await?);

    // Once that change is merged the thread reads as merged, in its status, its detail and
    // the thread list, and asks nobody for a retry. The work itself stays failed.
    sqlx::query("UPDATE source_submissions SET state='merged',merge_sha='d',approved_by=$2,approved_at=now(),updated_at=now() WHERE id=$1")
        .bind(submission).bind(actor).execute(&pool).await?;
    let status = super::status(&state, actor, org, thread).await?;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["attention"], merged_status(), "{status}");
    let view = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(view["stage"], "Merged", "{view}");
    assert_eq!(view["state"], "Done", "{view}");
    let mut conn = pool.acquire().await?;
    let listed = projections_in_tx(&mut conn, &[thread], actor).await?.0;
    assert_eq!(listed[&thread]["stage"], "Merged", "{listed:?}");
    drop(conn);

    // A later change on the same thread that is not merged asks for the retry again.
    let later = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,created_at) VALUES($1,$2,$3,$4,'d','e','f',$5,now()+interval '1 second')")
        .bind(later).bind(project).bind(thread).bind(repository).bind(actor).execute(&pool).await?;
    failed(&super::status(&state, actor, org, thread).await?);
    sqlx::query("DELETE FROM source_submissions WHERE id=$1")
        .bind(later)
        .execute(&pool)
        .await?;

    // Work that a member retried after the merge and that failed again asks for a retry:
    // the merged change is not what that session was doing.
    sqlx::query("INSERT INTO team_delivery_retries(thread_id,actor_id,operation_id,delivery_id,grant_id,created_at) SELECT $1,$2,'retry-after-merge',id,$3,now()+interval '1 second' FROM team_deliveries WHERE thread_id=$1 LIMIT 1")
        .bind(thread).bind(actor).bind(grant).execute(&pool).await?;
    failed(&super::status(&state, actor, org, thread).await?);

    // A GitHub pull request has no submission. Studio records its head branch when it
    // merges it, and that branch names the thread. A pull request that is another
    // thread's, or one Studio reviewed and did not merge, leaves the retry prompt.
    sqlx::query("DELETE FROM team_delivery_retries WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM source_submissions WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    failed(&super::status(&state, actor, org, thread).await?);
    let operation = "INSERT INTO source_review_operations(id,project_id,actor_id,change_id,head_sha,base_sha,merge_method,stage,head_ref) VALUES($1,$2,$3,$4,'a','b','squash',$5,$6)";
    let other = Uuid::new_v4();
    sqlx::query(operation)
        .bind(Uuid::new_v4())
        .bind(project)
        .bind(actor)
        .bind("github:9:91")
        .bind("merged")
        .bind(format!("system/{}-other", &other.to_string()[..8]))
        .execute(&pool)
        .await?;
    let (pull, branch) = (
        Uuid::new_v4(),
        format!("system/{}-fix-login", &thread.to_string()[..8]),
    );
    sqlx::query(operation)
        .bind(pull)
        .bind(project)
        .bind(actor)
        .bind("github:9:92")
        .bind("reviewed")
        .bind(&branch)
        .execute(&pool)
        .await?;
    failed(&super::status(&state, actor, org, thread).await?);
    sqlx::query(
        "UPDATE source_review_operations SET stage='merged',merge_sha='c',updated_at=now() WHERE id=$1",
    )
    .bind(pull)
    .execute(&pool)
    .await?;
    let merged = merged_status();
    let status = super::status(&state, actor, org, thread).await?;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["attention"], merged, "{status}");
    assert_eq!(status["activity"]["kind"], "terminal");
    assert_eq!(status["activity"]["reason"], "merged");
    let view = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(view["stage"], "Merged", "{view}");
    let mut conn = pool.acquire().await?;
    let listed = projections_in_tx(&mut conn, &[thread], actor).await?.0;
    assert_eq!(listed[&thread]["state"], "Done", "{listed:?}");
    drop(conn);
    // A branch that names the whole thread id is the thread's too.
    sqlx::query("UPDATE source_review_operations SET head_ref=$2 WHERE id=$1")
        .bind(pull)
        .bind(format!("feature/{thread}"))
        .execute(&pool)
        .await?;
    assert_eq!(
        super::status(&state, actor, org, thread).await?["attention"],
        merged
    );
    // A merge from before Studio recorded the branch says nothing about a thread.
    sqlx::query("UPDATE source_review_operations SET head_ref=NULL WHERE id=$1")
        .bind(pull)
        .execute(&pool)
        .await?;
    failed(&super::status(&state, actor, org, thread).await?);
    sqlx::query("UPDATE source_review_operations SET head_ref=$2 WHERE id=$1")
        .bind(pull)
        .bind(&branch)
        .execute(&pool)
        .await?;
    // An Our Git change that still waits for its review comes first.
    let pending = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,'g','h','i',$5)")
        .bind(pending).bind(project).bind(thread).bind(repository).bind(actor).execute(&pool).await?;
    failed(&super::status(&state, actor, org, thread).await?);
    sqlx::query("DELETE FROM source_submissions WHERE id=$1")
        .bind(pending)
        .execute(&pool)
        .await?;
    // A retry after the pull request merged, failing again, asks for a retry.
    sqlx::query("INSERT INTO team_delivery_retries(thread_id,actor_id,operation_id,delivery_id,grant_id,created_at) SELECT $1,$2,'retry-after-pull-request',id,$3,now()+interval '1 second' FROM team_deliveries WHERE thread_id=$1 LIMIT 1")
        .bind(thread).bind(actor).bind(grant).execute(&pool).await?;
    failed(&super::status(&state, actor, org, thread).await?);
    for terminal in ["completed", "failed", "stopped"] {
        sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(terminal)
            .execute(&pool)
            .await?;
        let detail = crate::workspace::project_thread(&state, actor, thread).await?;
        let list = crate::workspace::list_threads(&state, actor, Some(org), Some(project)).await?;
        let summary = list
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(thread))
            .unwrap();
        assert_eq!(
            detail["teamWork"]["activity"]["kind"], "terminal",
            "{detail}"
        );
        assert_eq!(
            detail["teamWork"]["activity"]["reason"], terminal,
            "{detail}"
        );
        for key in ["kind", "reason", "execution"] {
            assert_eq!(
                summary["teamWork"]["activity"][key], detail["teamWork"]["activity"][key],
                "{key}"
            );
        }
    }
    Ok(())
}

async fn assert_activity(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    kind: &str,
    reason: &str,
) -> anyhow::Result<()> {
    let status = super::status(state, actor, org, thread).await?;
    let detail = crate::workspace::project_thread(state, actor, thread).await?;
    let list = crate::workspace::list_threads(state, actor, Some(org), Some(project)).await?;
    let summary = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(thread))
        .unwrap();
    for activity in [
        &status["activity"],
        &detail["teamWork"]["activity"],
        &summary["teamWork"]["activity"],
    ] {
        assert_eq!(activity["kind"], kind, "{activity}");
        assert_eq!(activity["reason"], reason, "{activity}");
        assert_eq!(activity["execution"], status["activity"]["execution"]);
    }
    Ok(())
}

/// `team.answer` refuses an answer while work is stopped or failed, so neither asks for one:
/// a failed thread asks for the retry that makes its question answerable again.
#[test]
fn ended_work_does_not_ask_for_an_answer_it_would_refuse() {
    let respondent = Uuid::new_v4();
    let signals = |state: &str| Signals {
        state: state.into(),
        progress: String::new(),
        starter: respondent,
        can_code: true,
        proposals: vec![],
        environment: None,
        lost_reason: None,
        moving: false,
        wake_requested: false,
        capacity_wait: None,
        machine_wait: None,
        question: Some((
            Uuid::new_v4(),
            "Which region ships first?".into(),
            respondent,
        )),
        delivery: None,
        last_delivery: None,
        change_merged: false,
        reopened_stop: false,
        changes: vec![],
        execution: Value::Null,
        serving: false,
        continuation: false,
        last_turn: None,
        asked: Default::default(),
    };
    let kind = |state: &str| derive(&signals(state), respondent)["waitingFor"]["kind"].clone();
    assert_eq!(kind("waiting"), "question");
    assert_eq!(kind("failed"), "failed");
    assert_eq!(
        derive(&signals("stopped"), respondent)["stage"],
        "Execution stopped"
    );
}

fn failed(change_merged: bool, can_code: bool) -> Signals {
    Signals {
        state: "failed".into(),
        progress: "Delivery execution failed: the model budget is used up.".into(),
        starter: Uuid::new_v4(),
        can_code,
        proposals: vec![],
        environment: None,
        lost_reason: None,
        moving: false,
        wake_requested: false,
        capacity_wait: None,
        machine_wait: None,
        question: None,
        delivery: None,
        last_delivery: Some(Uuid::new_v4()),
        change_merged,
        reopened_stop: false,
        changes: vec![],
        execution: json!({"conversationId":Uuid::new_v4(),"sessionId":"supervisor","retryId":null,"generation":1}),
        serving: false,
        continuation: false,
        last_turn: None,
        asked: Default::default(),
    }
}

/// Foundry, 12 November 2026: a thread's agent pushed and validated its change, then its
/// last turn ran out of model budget. A member approved the change and it merged, and the
/// thread still read "Execution failed / Needs you" with a retry prompt.
#[test]
fn failed_work_whose_change_is_merged_reads_as_merged() {
    let viewer = Uuid::new_v4();
    let merged =
        json!({"stage":"Merged","state":"Done","waitingFor":null,"progressBeforeMerge":true});
    assert_eq!(derive(&failed(true, true), viewer), merged);
    // Its starter is not asked to connect a subscription for a session nobody needs.
    assert_eq!(derive(&failed(true, false), viewer), merged);
    // Knowledge the thread proposed still waits for its decision.
    let proposed = Signals {
        proposals: vec![Uuid::new_v4()],
        ..failed(true, true)
    };
    assert_eq!(
        derive(&proposed, viewer)["waitingFor"]["kind"],
        "knowledge_acceptance"
    );
}

/// Grok Run, 14 November 2026: a bot approved and merged a thread's pull request while the
/// thread still ran its checks, and the thread read "Execution in progress" beside "Merged
/// as …". A merge now ends that work as a stop does (`end_merged_in_tx`), and stopped work
/// whose change is merged reads as that change. A member's stop of unmerged work stays one.
#[test]
fn stopped_work_whose_change_is_merged_reads_as_merged() {
    let now = chrono::Utc::now();
    let ended = Signals {
        state: "stopped".into(),
        ..failed(true, true)
    };
    // A stop's progress already says why the work ended, so it is not named as the last.
    assert_eq!(
        derive(&ended, Uuid::new_v4()),
        json!({"stage":"Merged","state":"Done","waitingFor":null,"progressBeforeMerge":false})
    );
    assert_eq!(derive_activity(&ended, now)["reason"], "merged");
    let stopped = Signals {
        state: "stopped".into(),
        ..failed(false, true)
    };
    assert_eq!(
        derive(&stopped, Uuid::new_v4()),
        json!({"stage":"Execution stopped","state":"Done","waitingFor":null})
    );
    assert_eq!(derive_activity(&stopped, now)["reason"], "stopped");
}

/// Claude tenant run, 15 November 2026: a thread completed and opened its pull request, a bot
/// approved and merged it, and the thread and the thread list still read "Execution complete".
/// Completed work whose change is merged reads as that change; completed work whose change is
/// not merged stays complete, and work that still runs is not read as merged.
#[test]
fn completed_work_whose_change_is_merged_reads_as_merged() {
    let (now, viewer) = (chrono::Utc::now(), Uuid::new_v4());
    let merged = Signals {
        state: "completed".into(),
        ..failed(true, true)
    };
    let attention = derive(&merged, viewer);
    assert_eq!(
        attention,
        json!({"stage":"Merged","state":"Done","waitingFor":null,"progressBeforeMerge":true})
    );
    assert_eq!(derive_activity(&merged, now)["reason"], "merged");
    for execution in [None, Some("completed")] {
        assert_eq!(
            crate::workspace::thread_attention(
                Some(attention.clone()),
                "discovery",
                execution,
                true,
                false
            )["stage"],
            "Merged"
        );
    }
    let open = Signals {
        state: "completed".into(),
        ..failed(false, true)
    };
    assert_eq!(
        derive(&open, viewer),
        json!({"stage":"Execution complete","state":"Done","waitingFor":null})
    );
    assert_eq!(derive_activity(&open, now)["reason"], "completed");
    for state in ["running", "queued"] {
        let working = Signals {
            state: state.into(),
            ..failed(true, true)
        };
        assert_ne!(derive(&working, viewer)["stage"], "Merged", "{state}");
        assert_ne!(
            derive_activity(&working, now)["kind"],
            "terminal",
            "{state}"
        );
    }
}

fn change(state: &str, by: Uuid) -> outside_attention::OutsideChange {
    outside_attention::OutsideChange {
        id: String::new(),
        state: state.into(),
        requested_by: by,
    }
}

/// Done means completed work with no change still open. One merged change of several is not the
/// end; a change raised from a branch counts like the delivery's own.
#[test]
fn completed_work_is_done_only_when_no_change_is_open() {
    let viewer = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let completed = |changes: Vec<outside_attention::OutsideChange>| Signals {
        state: "completed".into(),
        changes,
        ..failed(false, true)
    };
    let read = |s: &Signals| {
        let a = derive(s, viewer);
        (
            a["stage"].as_str().unwrap().to_owned(),
            a["state"].as_str().unwrap().to_owned(),
        )
    };
    let is = |stage: &str, state: &str| (stage.to_owned(), state.to_owned());
    // None merged, none open: Done with no change.
    assert_eq!(read(&completed(vec![])), is("Execution complete", "Done"));
    // A merged branch change, none open: Done.
    assert_eq!(
        read(&completed(vec![change("merged", owner)])),
        is("Merged", "Done")
    );
    // Merged and another still pending: waits on the viewer, not Done.
    assert_eq!(
        read(&completed(vec![
            change("merged", owner),
            change("pending", owner)
        ])),
        is("Review the change", "Needs you")
    );
    // The delivery's own change merged while a branch change is held: waits on its owner.
    let held = Signals {
        change_merged: true,
        ..completed(vec![change("held", owner)])
    };
    assert_eq!(read(&held), is("Change held", "Working"));
    assert_eq!(
        read(&completed(vec![change("approved", owner)])),
        is("Merging the change", "Working")
    );
    // Stopped work stays stopped whatever its changes.
    let stopped = Signals {
        state: "stopped".into(),
        changes: vec![change("pending", owner)],
        ..failed(false, true)
    };
    assert_eq!(read(&stopped), is("Execution stopped", "Done"));
    assert_eq!(
        derive_activity(
            &completed(vec![change("merged", owner)]),
            chrono::Utc::now()
        )["reason"],
        "merged"
    );
}

/// A change that is pending, available, held or absent leaves the retry prompt as it was.
#[test]
fn failed_work_whose_change_is_not_merged_asks_for_a_retry() {
    let signals = failed(false, true);
    let attention = derive(&signals, Uuid::new_v4());
    assert_eq!(attention["stage"], "Execution failed");
    assert_eq!(attention["state"], "Needs you");
    let waiting = &attention["waitingFor"];
    assert_eq!(waiting["kind"], "failed");
    assert_eq!(waiting["actionRequired"], true);
    assert_eq!(waiting["deliveryId"], json!(signals.last_delivery));
    assert_eq!(
        waiting["message"],
        "Delivery execution failed: the model budget is used up. An authorized teammate can retry it."
    );
    // A line that says what to ask Chief for gets no second way out.
    for line in [
        "Delivery execution failed: A model call failed. Ask Chief to retry this thread.",
        "Delivery execution failed: The model refused this request. Ask Chief to start a new thread with a changed request.",
    ] {
        let named = Signals {
            progress: line.into(),
            ..failed(false, true)
        };
        assert_eq!(
            derive(&named, Uuid::new_v4())["waitingFor"]["message"],
            line
        );
    }
    // Only failed work reads its change: the signal is not set for any other state.
    let running = Signals {
        state: "running".into(),
        ..failed(false, true)
    };
    assert_eq!(derive(&running, Uuid::new_v4())["state"], "Working");
}

#[test]
fn activity_lifecycle_table_uses_work_and_current_environment_not_attention() {
    let now = chrono::Utc::now();
    for (work, phase, serving, wake, expected, reason) in [
        ("running", Some("active"), true, false, "active", "running"),
        (
            "running",
            Some("active"),
            false,
            false,
            "unknown",
            "unconfirmed_execution",
        ),
        (
            "running",
            None,
            false,
            false,
            "unknown",
            "unconfirmed_execution",
        ),
        (
            "running",
            Some("retired"),
            false,
            false,
            "unknown",
            "unconfirmed_execution",
        ),
        (
            "running",
            Some("requested"),
            false,
            false,
            "starting",
            "requested",
        ),
        (
            "running",
            Some("starting"),
            true,
            false,
            "starting",
            "starting",
        ),
        ("running", Some("lost"), false, false, "starting", "lost"),
        (
            "running",
            Some("suspended"),
            false,
            true,
            "starting",
            "wake",
        ),
        (
            "running",
            Some("suspended"),
            false,
            false,
            "asleep",
            "suspended",
        ),
        (
            "running",
            Some("quiesced"),
            false,
            false,
            "asleep",
            "quiesced",
        ),
        ("ready", Some("active"), true, false, "waiting", "ready"),
        (
            "waiting",
            Some("starting"),
            false,
            false,
            "waiting",
            "waiting",
        ),
        ("blocked", Some("active"), true, false, "waiting", "blocked"),
        ("queued", Some("active"), true, false, "queued", "delivery"),
        (
            "completed",
            Some("active"),
            true,
            true,
            "terminal",
            "completed",
        ),
        ("failed", Some("active"), true, true, "terminal", "failed"),
        (
            "stopped",
            Some("starting"),
            true,
            true,
            "terminal",
            "stopped",
        ),
    ] {
        let mut s = failed(false, true);
        s.state = work.into();
        s.environment = phase.map(str::to_owned);
        s.serving = serving;
        s.wake_requested = wake;
        let result = derive_activity(&s, now);
        assert_eq!(result["kind"], expected, "{work}/{phase:?}: {result}");
        assert_eq!(result["reason"], reason);
        assert_eq!(result["execution"], s.execution);
        assert_eq!(result["observedAt"], json!(now));
    }
}

#[test]
fn activity_precedence_covers_human_waits_sleep_capacity_backoff_and_continuation() {
    let now = chrono::Utc::now();
    let mut s = failed(false, true);
    s.state = "running".into();
    s.environment = Some("active".into());
    s.serving = true;
    s.last_turn = Some("turn.failed".into());
    assert_eq!(derive_activity(&s, now)["reason"], "failed_turn");
    s.last_turn = Some("turn.started".into());
    s.continuation = true;
    assert_eq!(derive_activity(&s, now)["reason"], "continuation");
    s.question = Some((Uuid::new_v4(), "Approve?".into(), Uuid::new_v4()));
    assert_eq!(derive_activity(&s, now)["kind"], "waiting");
    s.question = None;
    s.proposals.push(Uuid::new_v4());
    assert_eq!(derive_activity(&s, now)["reason"], "knowledge_acceptance");
    s.proposals.clear();
    s.environment = Some("suspended".into());
    s.continuation = false;
    s.delivery = Some(Delivery {
        id: Uuid::new_v4(),
        state: "queued".into(),
        attempts: 1,
        failure_code: Some("timeout".into()),
        next_attempt_at: now + chrono::Duration::seconds(30),
    });
    assert_eq!(derive_activity(&s, now)["reason"], "backoff");
    s.capacity_wait = Some("Waiting".into());
    assert_eq!(derive_activity(&s, now)["reason"], "capacity");
    s.capacity_wait = None;
    s.delivery.as_mut().unwrap().next_attempt_at = now;
    assert_eq!(derive_activity(&s, now)["reason"], "wake");
    for state in ["blocked", "exhausted"] {
        s.delivery.as_mut().unwrap().state = state.into();
        assert_eq!(derive_activity(&s, now)["kind"], "waiting");
    }
    s.state = "failed".into();
    s.change_merged = true;
    s.question = Some((Uuid::new_v4(), "Old question".into(), Uuid::new_v4()));
    s.continuation = true;
    assert_eq!(derive_activity(&s, now)["reason"], "merged");
    assert_eq!(
        project_activity(Some(derive_activity(&s, now)), Some("paused"), true, true)["kind"],
        "terminal"
    );
    for backend in ["paused", "uncertain", "blocked", "cancelled"] {
        let terminal = project_activity(Some(derive_activity(&s, now)), Some(backend), true, true);
        assert_eq!(terminal["kind"], "terminal");
        assert_eq!(terminal["reason"], "merged");
    }
    s.state = "running".into();
    s.question = None;
    s.delivery = None;
    s.continuation = false;
    s.environment = Some("active".into());
    s.serving = true;
    for (phase, initial) in [("active", "active"), ("starting", "starting")] {
        s.environment = Some(phase.into());
        let activity = derive_activity(&s, now);
        assert_eq!(activity["kind"], initial);
        for (backend, asked, kind, reason) in [
            (Some("paused"), false, "unknown", "unconfirmed_execution"),
            (Some("uncertain"), false, "unknown", "unconfirmed_execution"),
            (Some("blocked"), false, "waiting", "blocked"),
            (Some("cancelled"), true, "terminal", "cancelled"),
            (None, true, "waiting", "question"),
        ] {
            let projected = project_activity(Some(activity.clone()), backend, true, asked);
            assert_eq!(
                projected["kind"], kind,
                "{initial}/{backend:?}: {projected}"
            );
            assert_eq!(projected["reason"], reason);
            assert_eq!(projected["execution"], activity["execution"]);
        }
        let restricted = project_activity(Some(activity), Some("running"), false, false);
        assert_eq!(restricted["kind"], "restricted");
        assert_eq!(restricted["reason"], "source_access");
        assert_eq!(restricted["execution"], Value::Null);
        let undelegated = project_activity(None, None, true, false);
        assert_eq!(
            undelegated["kind"], "none",
            "A thread without delegated work has no activity, not an unknown one"
        );
        assert_eq!(undelegated["reason"], "no_delegated_work");
    }
    for status in [
        "paused",
        "uncertain",
        "failed",
        "completed",
        "stopped",
        "actionRequired",
        "approval",
    ] {
        assert_eq!(
            project_activity(None, Some(status), true, false)["kind"],
            "unknown"
        );
    }
    // Without delegated work or any other execution there is nothing to confirm: `none`, not `unknown`.
    assert_eq!(project_activity(None, None, true, false)["kind"], "none");
    assert_eq!(
        project_activity(None, Some("running"), true, false)["kind"],
        "unknown"
    );
}

#[test]
fn activity_execution_changes_only_for_authoritative_retry_session_or_generation() {
    let now = chrono::Utc::now();
    let mut s = failed(false, true);
    let terminal = derive_activity(&s, now);
    s.state = "running".into();
    s.environment = Some("active".into());
    s.serving = true;
    assert_eq!(derive_activity(&s, now)["execution"], terminal["execution"]);
    for (field, replacement) in [
        ("sessionId", json!("replacement-supervisor")),
        ("retryId", json!(Uuid::new_v4())),
        ("generation", json!(2)),
    ] {
        let original = s.execution.clone();
        s.execution[field] = replacement;
        assert_ne!(derive_activity(&s, now)["execution"], terminal["execution"]);
        s.execution = original;
    }
}

#[test]
fn activity_starting_and_serving_outrank_capacity_and_backoff() {
    let now = chrono::Utc::now();
    let mut s = failed(false, true);
    s.state = "running".into();
    s.environment = Some("active".into());
    s.serving = true;
    s.capacity_wait = Some("Waiting".into());
    s.delivery = Some(Delivery {
        id: Uuid::new_v4(),
        state: "queued".into(),
        attempts: 1,
        failure_code: Some("timeout".into()),
        next_attempt_at: now + chrono::Duration::seconds(30),
    });
    assert_eq!(derive_activity(&s, now)["kind"], "active");
    s.wake_requested = true;
    assert_eq!(derive_activity(&s, now)["reason"], "wake");
    s.wake_requested = false;
    s.environment = Some("starting".into());
    assert_eq!(derive_activity(&s, now)["kind"], "starting");
    s.environment = Some("lost".into());
    assert_eq!(derive_activity(&s, now)["kind"], "starting");
    s.environment = Some("requested".into());
    assert_eq!(derive_activity(&s, now)["reason"], "capacity");
    s.environment = Some("active".into());
    s.continuation = true;
    assert_eq!(derive_activity(&s, now)["reason"], "continuation");
    s.state = "completed".into();
    assert_eq!(derive_activity(&s, now)["kind"], "terminal");
}

/// A planned move to Docker waits as a move: the thread never says the environment
/// stopped serving or is being recovered.
#[test]
fn a_move_to_docker_waits_as_a_move_not_a_recovery() {
    let signals = Signals {
        environment: Some("lost".into()),
        lost_reason: Some("Docker requested; this sandbox cannot copy its workspace".into()),
        moving: true,
        ..failed(false, true)
    };
    let waiting = environment(&signals).unwrap();
    let message = waiting["message"].as_str().unwrap();
    assert!(
        message.starts_with("The delivery environment is moving to a sandbox that can run Docker."),
        "{message}"
    );
    assert!(
        !message.contains("recovering") && !message.contains("stopped serving"),
        "{message}"
    );
    // With the command that asked for Docker, the wait names it.
    let triggered = Signals {
        environment: Some("lost".into()),
        lost_reason: Some("Docker capability requested Triggered by: docker compose up -d".into()),
        moving: true,
        ..failed(false, true)
    };
    assert_eq!(
        environment(&triggered).unwrap()["message"],
        "The delivery environment is moving to a sandbox that can run Docker, because the agent ran: docker compose up -d. A move usually takes a few minutes. It has not finished."
    );
}

/// While no machine is free the thread says that, and gives no time. It promises files only
/// where they are: a sandbox that takes over for a lost one holds none.
#[test]
fn a_thread_that_waits_for_a_machine_says_so_and_gives_no_time() {
    let now = chrono::Utc::now();
    let waiting = |phase: &str, waits| Signals {
        state: "running".into(),
        environment: Some(phase.into()),
        wake_requested: phase == "suspended",
        machine_wait: Some(waits),
        ..failed(false, true)
    };
    let new = "The delivery environment waits for a free machine. It starts by itself when there is one. You can stop the thread at any time.";
    let kept = "The delivery environment waits for a free machine. It keeps its files and starts by itself when there is one. You can stop the thread at any time.";
    for (phase, waits, says) in [
        ("requested", Waits::New, new),
        ("lost", Waits::New, new),
        ("lost", Waits::Kept, kept),
        ("lost", Waits::Move, kept),
        ("suspended", Waits::Kept, kept),
    ] {
        let signals = waiting(phase, waits);
        let view = derive(&signals, Uuid::new_v4());
        assert_eq!(view["state"], "Working", "{phase} {waits:?}");
        assert_eq!(view["waitingFor"]["message"], says, "{phase} {waits:?}");
        assert_eq!(view["waitingFor"]["waitsForMachine"], true);
        let activity = derive_activity(&signals, now);
        assert_eq!(activity["kind"], "starting", "{phase} {waits:?}");
        assert_eq!(activity["reason"], "machine", "{phase} {waits:?}");
    }
    let moving = Signals {
        lost_reason: Some("Docker capability requested Triggered by: docker compose up -d".into()),
        moving: true,
        ..waiting("lost", Waits::Move)
    };
    assert_eq!(
        environment(&moving).unwrap()["message"],
        "The delivery environment is moving to a sandbox that can run Docker, because the agent ran: docker compose up -d. It waits for a free machine. The files stay in the old sandbox until the move is done. You can stop the thread at any time."
    );
    // The team's own limit is the reason people can act on, and a thread that sleeps waits
    // for nothing.
    let held = Signals {
        capacity_wait: Some("All 9 sandbox places are taken.".into()),
        ..waiting("requested", Waits::New)
    };
    let message = environment(&held).unwrap()["message"].clone();
    assert!(
        message.as_str().unwrap().starts_with("All 9 sandbox"),
        "{message}"
    );
    let asleep = Signals {
        wake_requested: false,
        ..waiting("suspended", Waits::Kept)
    };
    assert!(environment(&asleep).is_none());
    assert_eq!(derive_activity(&asleep, now)["kind"], "asleep");
}

/// An owner that stopped restarting an environment says so in its loss reason. The
/// thread then tells the person what stopped, why and the one step, and says
/// "recovering" only while a retry is really pending.
#[test]
fn a_thread_the_owner_stopped_restarting_says_so() {
    let lost = |reason: &str, wake_requested: bool| {
        let signals = Signals {
            environment: Some("lost".into()),
            lost_reason: Some(reason.into()),
            wake_requested,
            ..failed(false, true)
        };
        environment(&signals).unwrap()["message"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let parked = "restarts stopped after 8 failed tries; last cause: agent did not answer";
    let stopped = lost(parked, false);
    assert!(
        stopped.starts_with(concat!(
            studio_core::product_name!(),
            " stopped trying to restart the delivery environment after 8 tries."
        )),
        "{stopped}"
    );
    assert!(
        stopped.contains("The last cause was: agent did not answer."),
        "{stopped}"
    );
    assert!(
        stopped.contains("Send a message or retry the thread to try again."),
        "{stopped}"
    );
    assert!(!stopped.contains("recovering"), "{stopped}");
    // The person asked: a retry is pending.
    assert!(lost(parked, true).contains("trying to restart the delivery environment again"));
    // Any other loss keeps the recovering text, without the owner's reason: that stays in
    // `lostReason`, for operators.
    for reason in ["sandbox deleted", "starting with no boot in progress"] {
        assert_eq!(
            lost(reason, false),
            concat!(
                "The delivery environment stopped serving; ",
                studio_core::product_name!(),
                " is recovering it."
            )
        );
        let signals = Signals {
            environment: Some("lost".into()),
            lost_reason: Some(reason.into()),
            ..failed(false, true)
        };
        let waiting = environment(&signals).unwrap();
        assert_eq!(waiting["lostReason"], reason, "{waiting}");
        assert!(
            !waiting["message"].as_str().unwrap().contains(reason),
            "{waiting}"
        );
    }
}

/// A workspace the owner stopped starting says how often, why and the one step.
/// Without the owner's reason it directs hosted users to Hamster support and
/// self-hosted users to an admin of their instance.
#[test]
fn a_workspace_the_owner_stopped_starting_says_so() {
    let text = |class, retry, reason, hosted| match super::workspace::start_failed(
        class, retry, reason, hosted,
    ) {
        AppError::WorkspaceStartFailed(text) => text,
        other => panic!("{other:?}"),
    };
    let stopped = text(
        Some("startup_failed"),
        None,
        Some("restarts stopped after 8 failed tries; last cause: agent readiness wait elapsed"),
        true,
    );
    assert!(
        stopped.contains("stopped trying to start Chief's workspace after 8 tries"),
        "{stopped}"
    );
    assert!(
        stopped.contains("The last cause was: agent readiness wait elapsed."),
        "{stopped}"
    );
    assert!(
        stopped.contains("Ask Chief again to try once more."),
        "{stopped}"
    );
    let hosted_bare = text(Some("startup_failed"), None, None, true);
    assert!(
        hosted_bare.contains("Contact the Hamster team at support@tryhamster.com to restore it."),
        "{hosted_bare}"
    );
    assert!(!hosted_bare.contains("Studio"), "{hosted_bare}");
    let self_hosted_bare = text(Some("startup_failed"), None, None, false);
    assert!(
        self_hosted_bare.contains("Ask an admin of this instance to restore it."),
        "{self_hosted_bare}"
    );
    assert!(!self_hosted_bare.contains("Studio"), "{self_hosted_bare}");
    assert!(
        !self_hosted_bare.contains("support@tryhamster.com"),
        "{self_hosted_bare}"
    );
    // A retry still pending is a wait, not a failure.
    let later = chrono::Utc::now() + chrono::Duration::minutes(2);
    for (class, says, told) in [
        (Some("capacity"), "waiting for space to start", true),
        (
            Some("provisioning_timeout"),
            "took too long to start. The next attempt starts by itself",
            true,
        ),
        (Some("startup_failed"), "is recovering", false),
        (None, "is recovering", false),
    ] {
        let wait = super::workspace::start_failed(class, Some(later), None, true);
        assert!(matches!(wait, AppError::Unavailable(_)), "{class:?}");
        assert!(wait.to_string().contains(says), "{class:?}: {wait}");
        assert!(super::workspace::is_starting(&wait), "{class:?}: {wait}");
        assert_eq!(super::workspace::waits_to_start(&wait), told, "{class:?}");
    }
}

#[test]
fn a_working_thread_and_a_starting_environment_give_an_estimate() {
    let working = Signals {
        state: "running".into(),
        ..failed(false, true)
    };
    let view = derive(&working, Uuid::new_v4());
    assert!(
        view["expectation"]
            .as_str()
            .is_some_and(|t| t.contains("about 4 minutes")),
        "{view}"
    );
    let signals = Signals {
        environment: Some("starting".into()),
        ..working
    };
    let waiting = environment(&signals).expect("a starting environment explains the wait");
    let message = waiting["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("about 2 minutes") && message.contains("longer than usual"),
        "{message}"
    );
}

/// The hosted model is the default: a starter without a coding subscription does not wait
/// for one. Without the hosted model, the starter still must connect one.
#[test]
fn a_coding_subscription_is_needed_only_without_the_hosted_model() {
    assert!(starter_can_code(true, false, false));
    assert!(starter_can_code(false, true, false));
    assert!(starter_can_code(false, false, true));
    assert!(!starter_can_code(false, false, false));
    let viewer = Uuid::new_v4();
    let waiting = derive(&failed(false, false), viewer);
    assert_eq!(
        waiting["waitingFor"]["kind"], "coding_subscription",
        "{waiting}"
    );
    let hosted = derive(&failed(false, starter_can_code(true, false, false)), viewer);
    assert_eq!(hosted["waitingFor"]["kind"], "failed", "{hosted}");
}

/// Platform, 26 November 2026: a thread's own branch was brought up to a base that already held
/// its commits, and its earlier submission stayed pending beside merged and rejected changes.
/// Every change had ended, yet the thread read "A change waits for review". A change whose head
/// the base already holds is recorded merged, a rejected one leaves review, and with nothing
/// open the thread no longer asks for a review.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_thread_whose_changes_all_ended_stops_asking_for_review() -> anyhow::Result<()> {
    studio_db::test_util::isolated("attention_landed", |pool| async move {
        let (actor, thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Landed')").bind(actor).execute(&mut *tx).await?;
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let org = authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        let (project, repository) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Landed','landed')").bind(project).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3),($4,$2,$1,$1,'thread',$3),($5,$2,$1,$4,'conversation',$3)")
            .bind(project).bind(org).bind(actor).bind(thread).bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Landed',$5,now()+interval '1 hour')")
            .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Landed','Landed')").bind(thread).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','completed')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'landed','our-git','token','landed','organization',$2,'landed','landed','landed','active')")
            .bind(repository).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/landed','main',true)")
            .bind(repository).bind(project).execute(&mut *tx).await?;
        let pending = Uuid::new_v4();
        for (id, state, branch) in [
            (Uuid::new_v4(), "merged", Some("feat/a")),
            (Uuid::new_v4(), "rejected", Some("feat/b")),
            (pending, "pending", None),
        ] {
            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,source_branch) VALUES($1,$2,$3,$4,'a','b','c',$5,$6,$7)")
                .bind(id).bind(project).bind(thread).bind(repository).bind(actor).bind(state).bind(branch).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let asks_review = |pool: PgPool| async move {
            let mut conn = pool.acquire().await?;
            let attention = projections_in_tx(&mut conn, &[thread], actor).await?.0;
            anyhow::Ok(attention[&thread].to_string().contains("change_review"))
        };
        assert!(asks_review(pool.clone()).await?, "a pending change asks for review");

        // Its head is already on the base: it is recorded merged, once.
        assert!(crate::source::changes::record_landed_for_test(&pool, pending).await?);
        assert!(!crate::source::changes::record_landed_for_test(&pool, pending).await?);
        assert!(!asks_review(pool.clone()).await?, "every change merged or rejected");

        // A later change on the thread's branch asks again until it is rejected.
        let later = Uuid::new_v4();
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,created_at) VALUES($1,$2,$3,$4,'d','e','f',$5,now()+interval '1 second')")
            .bind(later).bind(project).bind(thread).bind(repository).bind(actor).execute(&pool).await?;
        assert!(asks_review(pool.clone()).await?, "a later pending change asks for review");
        sqlx::query("UPDATE source_submissions SET state='rejected',rejected_by=$2,rejected_at=now() WHERE id=$1")
            .bind(later).bind(actor).execute(&pool).await?;
        assert!(!asks_review(pool.clone()).await?, "a rejected change waits for nobody");
        Ok(())
    })
    .await
}

/// Foundry thread d69b0358, 1 Dec 2026: the owner stopped trying to move a lost sandbox,
/// and the thread read "In progress" for hours. Once the owner says it stopped, the thread
/// asks for a retry or a message; while that retry is pending it reads as working again.
#[test]
fn a_thread_whose_sandbox_the_owner_gave_up_on_needs_a_person() {
    let signals = |wake_requested: bool| Signals {
        state: "running".into(),
        environment: Some("lost".into()),
        lost_reason: Some(
            "restarts stopped after 3 failed tries; last cause: the move stopped".into(),
        ),
        wake_requested,
        last_delivery: None,
        ..failed(false, true)
    };
    let viewer = Uuid::new_v4();
    let stopped = derive(&signals(false), viewer);
    assert_eq!(stopped["state"], "Needs you", "{stopped}");
    assert_eq!(stopped["stage"], "Execution needs attention", "{stopped}");
    assert_eq!(
        stopped["waitingFor"]["kind"], "environment_stopped",
        "{stopped}"
    );
    assert!(
        stopped["waitingFor"]["message"]
            .as_str()
            .unwrap()
            .contains("Send a message or retry the thread to try again."),
        "{stopped}"
    );
    let retrying = derive(&signals(true), viewer);
    assert_ne!(retrying["state"], "Needs you", "{retrying}");
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_external_changes_drive_outside_attention_and_retire_joins() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("external_outside_attention", |pool| async move {
        let (_state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Ext','ext')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
            .bind(thread)
            .bind(org)
            .bind(project)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'External PR','Adopt')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        // A local session joined the thread, then raised an external PR (pending).
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,data,operation_id,created_at) VALUES($1,$2,$3,$4,$5,'joined',$6,'join:ext',now()-interval '2 minutes')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .bind(json!({"repository":"owner/repo","branch":"edwin/ext"}))
            .execute(&mut *tx)
            .await?;
        let link_id = Uuid::new_v4();
        sqlx::query("INSERT INTO thread_external_changes(id,project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,$3,'github','9','7',$4,$5)")
            .bind(link_id)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .bind(Uuid::new_v4())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        // Pending external change waits for review just like a raised Our Git change.
        let mut conn = pool.acquire().await?;
        let pending = projections_in_tx(&mut conn, &[thread], actor).await?.0;
        assert_eq!(
            pending[&thread]["waitingFor"]["kind"], "change_review",
            "{pending:?}"
        );
        drop(conn);

        // Once merged after the join, the thread reads Done and the earlier join no longer holds it open.
        sqlx::query("UPDATE thread_external_changes SET merged_at=now(),updated_at=now() WHERE id=$1")
            .bind(link_id)
            .execute(&pool)
            .await?;
        let mut conn = pool.acquire().await?;
        let done = projections_in_tx(&mut conn, &[thread], actor).await?.0;
        assert_eq!(done[&thread]["state"], "Done", "{done:?}");
        assert_eq!(done[&thread]["stage"], "Merged", "{done:?}");
        drop(conn);

        assert!(
            crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "thread must read done after external PR is merged"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_change_review_asks_reviewers_or_teammates_not_author() -> anyhow::Result<()> {
    studio_db::test_util::isolated("change_review_waiting_on", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let author: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let solo_project = Uuid::new_v4();
        let team_project = Uuid::new_v4();
        let solo_thread = Uuid::new_v4();
        let team_thread = Uuid::new_v4();
        let our_git_thread = Uuid::new_v4();
        let edwin = Uuid::new_v4();
        let third = Uuid::new_v4();
        let viewer = Uuid::new_v4();
        let merge_role = Uuid::new_v4();
        let read_role = Uuid::new_v4();
        let repository = Uuid::new_v4();

        let mut tx = pool.begin().await?;
        // Create two projects: solo_project (only author has Merge Git) and team_project (author, edwin, third have Merge Git; viewer has read only).
        for (project, name, slug) in [
            (solo_project, "Solo", "solo"),
            (team_project, "Team", "team"),
        ] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                .bind(project)
                .bind(org)
                .bind(name)
                .bind(slug)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(author)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Merge fixture',ARRAY['read','git_read','git_write','git_merge'])")
            .bind(merge_role)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Read fixture',ARRAY['read'])")
            .bind(read_role)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        for (id, name, email, role) in [
            (edwin, "Edwin Chow", "edwin@example.com", merge_role),
            (third, "Third Member", "third@example.com", merge_role),
            (viewer, "Viewer Only", "viewer@example.com", read_role),
        ] {
            sqlx::query("INSERT INTO users(id,email,name,active) VALUES($1,$2,$3,true)")
                .bind(id)
                .bind(email)
                .bind(name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)")
                .bind(org)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(team_project)
                .bind(id)
                .bind(role)
                .execute(&mut *tx)
                .await?;
        }
        for (thread, project, title) in [
            (solo_thread, solo_project, "Solo PR"),
            (team_thread, team_project, "Team GitHub PR"),
            (our_git_thread, team_project, "Team Our Git PR"),
        ] {
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(thread)
                .bind(org)
                .bind(project)
                .bind(author)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'Test')")
                .bind(thread)
                .bind(title)
                .execute(&mut *tx)
                .await?;
        }
        // Solo project: author raises external PR.
        sqlx::query("INSERT INTO thread_external_changes(id,project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,$3,'github','1','10',$4,$5)")
            .bind(Uuid::new_v4())
            .bind(solo_project)
            .bind(solo_thread)
            .bind(author)
            .bind(Uuid::new_v4())
            .execute(&mut *tx)
            .await?;
        // Team project: author raises external PR #174 (no explicit reviewer yet).
        sqlx::query("INSERT INTO thread_external_changes(id,project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,$3,'github','1268946705','174',$4,$5)")
            .bind(Uuid::new_v4())
            .bind(team_project)
            .bind(team_thread)
            .bind(author)
            .bind(Uuid::new_v4())
            .execute(&mut *tx)
            .await?;
        // Team project: author raises Our Git branch submission (no explicit reviewer yet).
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'team-og','our-git','token','team-og','organization',$2,'team-og','team-og','team-og','active')")
            .bind(repository)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/team','main',true)")
            .bind(repository)
            .bind(team_project)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,source_branch) VALUES($1,$2,$3,$4,'a','b','c',$5,'pending','feat/team')")
            .bind(Uuid::new_v4())
            .bind(team_project)
            .bind(our_git_thread)
            .bind(repository)
            .bind(author)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let status_for = |thread: Uuid, who: Uuid| {
            let state = state.clone();
            async move {
                let mut conn = state.pool.acquire().await?;
                let mut att = projections_in_tx(&mut conn, &[thread], who)
                    .await?
                    .0
                    .remove(&thread);
                drop(conn);
                let mut attention =
                    crate::workspace::thread_attention(att.take(), "discovery", None, true, false);
                crate::team_work::status::add_one(&state, who, org, thread, &mut attention).await;
                anyhow::Ok(attention)
            }
        };

        // 1. Solo project: author is the only Merge Git holder -> still sees Needs you.
        let solo_author = status_for(solo_thread, author).await?;
        assert_eq!(solo_author["waitingFor"]["kind"], "change_review");
        assert_eq!(solo_author["waitingFor"]["actorIds"], json!([author]));
        assert_eq!(solo_author["status"]["key"], "needs_you", "{solo_author}");

        // 2. Team project (GitHub PR and Our Git submission), no explicit reviewers:
        //    actorIds = [edwin, third] (sorted), NOT author and NOT viewer.
        let mut expected_teammates = vec![edwin, third];
        expected_teammates.sort_unstable();
        for thread in [team_thread, our_git_thread] {
            let as_author = status_for(thread, author).await?;
            assert_eq!(as_author["waitingFor"]["kind"], "change_review");
            assert_eq!(
                as_author["waitingFor"]["actorIds"],
                json!(expected_teammates),
                "{as_author}"
            );
            assert_eq!(as_author["status"]["key"], "waiting", "{as_author}");
            assert_eq!(
                as_author["status"]["action"]["kind"], "nudge",
                "{as_author}"
            );
            assert_ne!(
                as_author["status"]["action"]["recipientId"],
                json!(author),
                "{as_author}"
            );

            let as_edwin = status_for(thread, edwin).await?;
            assert_eq!(as_edwin["status"]["key"], "needs_you", "{as_edwin}");

            let as_viewer = status_for(thread, viewer).await?;
            assert_eq!(as_viewer["status"]["key"], "waiting", "{as_viewer}");
        }

        // 3. Explicit reviewer requested on team_thread: only Edwin sees Needs you;
        //    author and third see Waiting on Edwin Chow.
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,addressed,data,operation_id,created_at) VALUES($1,$2,$3,$4,$5,'review_requested','change','github:1268946705:174',$6,'{}'::jsonb,'req:1',now())")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(team_project)
            .bind(team_thread)
            .bind(author)
            .bind(vec![edwin])
            .execute(&pool)
            .await?;

        let as_author_named = status_for(team_thread, author).await?;
        assert_eq!(
            as_author_named["waitingFor"]["actorIds"],
            json!([edwin]),
            "{as_author_named}"
        );
        assert_eq!(as_author_named["status"]["key"], "waiting");
        assert_eq!(as_author_named["status"]["label"], "Waiting on Edwin Chow");
        assert_eq!(status_for(team_thread, edwin).await?["status"]["key"], "needs_you");
        assert_eq!(status_for(team_thread, third).await?["status"]["key"], "waiting");

        // 4. Withdrawing the review request reverts to all teammate Merge Git holders.
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,addressed,data,operation_id,created_at) VALUES($1,$2,$3,$4,$5,'review_withdrawn','change','github:1268946705:174',$6,'{}'::jsonb,'wd:1',now()+interval '1 second')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(team_project)
            .bind(team_thread)
            .bind(author)
            .bind(vec![edwin])
            .execute(&pool)
            .await?;

        let after_withdraw = status_for(team_thread, author).await?;
        assert_eq!(
            after_withdraw["waitingFor"]["actorIds"],
            json!(expected_teammates),
            "{after_withdraw}"
        );
        assert_eq!(status_for(team_thread, third).await?["status"]["key"], "needs_you");

        // 5. Private thread in team_project: non-member project mergers (edwin, third) lack
        //    read access and must NOT be assigned to change_review; once edwin is granted read
        //    on the private thread, only edwin is assigned (still excluding third).
        let private_thread = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
            .bind(private_thread)
            .bind(org)
            .bind(team_project)
            .bind(author)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Private PR','Secret')")
            .bind(private_thread)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')")
            .bind(private_thread)
            .bind(author)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(private_thread)
            .bind(author)
            .bind(read_role)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO thread_external_changes(id,project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,$3,'github','1268946705','175',$4,$5)")
            .bind(Uuid::new_v4())
            .bind(team_project)
            .bind(private_thread)
            .bind(author)
            .bind(Uuid::new_v4())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let private_solo = status_for(private_thread, author).await?;
        assert_eq!(private_solo["waitingFor"]["kind"], "change_review");
        assert_eq!(
            private_solo["waitingFor"]["actorIds"],
            json!([author]),
            "non-member project mergers must not be assigned to a private thread: {private_solo}"
        );
        assert_eq!(private_solo["status"]["key"], "needs_you", "{private_solo}");

        // Grant edwin read on the private thread; third still cannot read it.
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(private_thread)
            .bind(edwin)
            .bind(read_role)
            .execute(&pool)
            .await?;

        let private_with_edwin = status_for(private_thread, author).await?;
        assert_eq!(
            private_with_edwin["waitingFor"]["actorIds"],
            json!([edwin]),
            "only the private-thread-readable project merger should be assigned: {private_with_edwin}"
        );
        assert_eq!(private_with_edwin["status"]["key"], "waiting");
        assert_eq!(status_for(private_thread, edwin).await?["status"]["key"], "needs_you");
        Ok(())
    })
    .await
}

/// Noodler, 14 December 2026: threads whose delivery was stopped and then reopened for local work
/// stayed In progress even after their external PRs merged or the thread was marked finished,
/// because attention kept reporting "Execution stopped" (`key: "stopped"`), which `status::derive`
/// rewrote to `"open"`.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_reopened_stopped_delivery_reads_done_after_external_merge_or_finish()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("reopened_stopped_delivery_done", |pool| async move {
        let (_state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        let grant = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Noodler','noodler')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Test',$5,now()+interval '1 hour')")
            .bind(grant)
            .bind(actor)
            .bind(org)
            .bind(project)
            .bind(Uuid::new_v4().to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread)
            .bind(org)
            .bind(project)
            .bind(actor)
            .bind(conversation)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Stopped then reopened','Fix locally')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'reopen:conv:1')")
            .bind(conversation)
            .bind(org)
            .bind(thread)
            .bind(project)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress,updated_at) VALUES($1,$2,$3,$4,$5,$6,'start:1','fixture','stopped','Stopped by person',now()-interval '10 minutes')")
            .bind(thread)
            .bind(org)
            .bind(project)
            .bind(conversation)
            .bind(actor)
            .bind(grant)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        // Before reopen: stopped delivery still reads Execution stopped (and not Done).
        let mut conn = pool.acquire().await?;
        let stopped = projections_in_tx(&mut conn, &[thread], actor).await?.0;
        assert_eq!(stopped[&thread]["stage"], "Execution stopped", "{stopped:?}");
        drop(conn);
        assert!(
            !crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "un-reopened stopped delivery must read closed, not done"
        );

        // Reopen after the stop + join from a local session + raise an external PR (pending).
        sqlx::query("INSERT INTO thread_closures(thread_id,state,note,set_by,set_at) VALUES($1,'reopened','Local session',$2,now()-interval '5 minutes')")
            .bind(thread)
            .bind(actor)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,data,operation_id,created_at) VALUES($1,$2,$3,$4,$5,'outcome',$6,'reopen:1',now()-interval '5 minutes')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .bind(json!({"state":"reopened"}))
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,data,operation_id,created_at) VALUES($1,$2,$3,$4,$5,'joined',$6,'join:1',now()-interval '4 minutes')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .bind(json!({"repository":"chowed/noodler","branch":"fix/loop-song"}))
            .execute(&pool)
            .await?;
        let link_id = Uuid::new_v4();
        sqlx::query("INSERT INTO thread_external_changes(id,project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,$3,'github','9','166',$4,$5)")
            .bind(link_id)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await?;

        // Pending external PR waits for review rather than staying Execution stopped.
        let mut conn = pool.acquire().await?;
        let pending = projections_in_tx(&mut conn, &[thread], actor).await?.0;
        assert_eq!(
            pending[&thread]["waitingFor"]["kind"], "change_review",
            "{pending:?}"
        );
        drop(conn);
        assert!(
            !crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "pending external PR must keep reopened stopped thread out of done"
        );

        // Once the external PR merges, the reopened stopped thread transitions to Done.
        sqlx::query("UPDATE thread_external_changes SET merged_at=now(),updated_at=now() WHERE id=$1")
            .bind(link_id)
            .execute(&pool)
            .await?;
        let mut conn = pool.acquire().await?;
        let merged = projections_in_tx(&mut conn, &[thread], actor).await?.0;
        assert_eq!(merged[&thread]["stage"], "Merged", "{merged:?}");
        assert_eq!(merged[&thread]["state"], "Done", "{merged:?}");
        drop(conn);
        assert!(
            crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "reopened stopped thread must read done after external PR merges"
        );

        // A "more_coming" close-out keeps the merged thread out of Done.
        sqlx::query("INSERT INTO thread_closeouts(thread_id,kind,reason,set_at) VALUES($1,'more_coming','Watch error volume',now())")
            .bind(thread)
            .execute(&pool)
            .await?;
        assert!(
            !crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "more_coming must keep reopened stopped thread out of done"
        );

        // Marking the thread finished with zero changes also transitions a reopened stopped thread to Done.
        let zero = Uuid::new_v4();
        let zero_conv = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(zero)
            .bind(org)
            .bind(project)
            .bind(actor)
            .bind(zero_conv)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Zero change reopened','No code needed')")
            .bind(zero)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'reopen:conv:2')")
            .bind(zero_conv)
            .bind(org)
            .bind(zero)
            .bind(project)
            .bind(actor)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress,updated_at) VALUES($1,$2,$3,$4,$5,$6,'start:2','fixture','stopped','Stopped',now()-interval '10 minutes')")
            .bind(zero)
            .bind(org)
            .bind(project)
            .bind(zero_conv)
            .bind(actor)
            .bind(grant)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO thread_closures(thread_id,state,note,set_by,set_at) VALUES($1,'reopened','Checking',$2,now()-interval '5 minutes')")
            .bind(zero)
            .bind(actor)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,data,operation_id,created_at) VALUES($1,$2,$3,$4,$5,'outcome',$6,'reopen:2',now()-interval '5 minutes')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(zero)
            .bind(actor)
            .bind(json!({"state":"reopened"}))
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,data,operation_id,created_at) VALUES($1,$2,$3,$4,$5,'outcome',$6,'finish:2',now()-interval '1 minute')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(zero)
            .bind(actor)
            .bind(json!({"state":"finished"}))
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO thread_closeouts(thread_id,kind,set_at) VALUES($1,'done',now()-interval '1 minute')")
            .bind(zero)
            .execute(&pool)
            .await?;
        assert!(
            crate::team_work::status::is_thread_done(&pool, zero, "discovery", None).await?,
            "reopened stopped thread marked finished with zero changes must read done"
        );
        Ok(())
    })
    .await
}
