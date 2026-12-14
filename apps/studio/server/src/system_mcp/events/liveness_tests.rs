//! Discovery asks lost across a restart, or whose session ended, against PostgreSQL.
use super::tests::{member, state_for, transcript, work};
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_lost_and_ended_asks_fail_with_recovery() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_liveness", lost_asks).await
}

/// An ask lost across a restart, or whose session ended, stops reporting `working` forever:
/// `read discovery/<invocationId>` fails it with a recovery step, and the events sweep sees the change.
async fn lost_asks(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let (_, invocation) = work(&pool, &owner).await?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database smokes run one at a time.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
        std::env::set_var(
            "STUDIO_BACKEND_CREDENTIALS_JSON",
            json!({"events":{"organizationId":owner.org_id,"tenantId":"tenant-events"}})
                .to_string(),
        );
    }
    let state = scoped(&state, &owner);
    let read = json!({ "invocationId": invocation });
    let get = || external_agents::execute(&state, &owner, "chief.get", &read);
    let age = |minutes: i32| {
        let pool = pool.clone();
        async move {
            for table in [
                "conversation_events SET recorded_at",
                "agent_conversations SET created_at",
            ] {
                let column = if table.starts_with("conversation_events") {
                    "conversation_id"
                } else {
                    "id"
                };
                sqlx::query(&format!(
                    "UPDATE {table}=now()-make_interval(mins=>$2) WHERE {column}=$1"
                ))
                .bind(invocation)
                .bind(minutes)
                .execute(&pool)
                .await?;
            }
            sqlx::query("UPDATE backend_operations SET updated_at=now()-make_interval(mins=>$2) WHERE resource_id=$1")
                .bind(invocation)
                .bind(minutes)
                .execute(&pool)
                .await?;
            anyhow::Ok(())
        }
    };
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'mcp-invocation-0123456789abcdef0123456789abcdef-start','agent_message','fixture','{}','complete')")
        .bind(owner.org_id).bind(invocation).bind(owner.actor_id).execute(&pool).await?;
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"message.received"}),
            json!({"type":"step.started"}),
        ],
    )
    .await?;

    let status = get().await?;
    assert_eq!(status["status"], "working", "{status}");
    assert!(status["progress"]["lastActivityAt"].is_string(), "{status}");
    assert!(status["progress"].get("stalled").is_none(), "{status}");
    // The card times the ask, not the conversation: a conversation started half an hour ago
    // and asked again two minutes ago reports the ask's start.
    sqlx::query(
        "UPDATE agent_conversations SET created_at=now()-interval '30 minutes' WHERE id=$1",
    )
    .bind(invocation)
    .execute(&pool)
    .await?;
    sqlx::query(
        "UPDATE backend_operations SET updated_at=now()-interval '2 minutes' WHERE resource_id=$1",
    )
    .bind(invocation)
    .execute(&pool)
    .await?;
    let status = get().await?;
    let started = chrono::DateTime::parse_from_rfc3339(status["createdAt"].as_str().unwrap())?;
    let since = (chrono::Utc::now() - started.with_timezone(&chrono::Utc)).num_seconds();
    assert!((60..180).contains(&since), "started {since}s ago: {status}");
    // A follow-up waits for the earlier ask to finish.
    let follow_up = json!({"message":"And then?","idempotencyKey":"follow-1","continueInvocationId":invocation});
    assert!(matches!(
        external_agents::execute(&state, &owner, "chief.start", &follow_up).await,
        Err(AppError::Conflict(_))
    ));

    age(20).await?;
    let status = get().await?;
    assert_eq!(status["status"], "working");
    assert!(
        status["progress"]["stalled"]["reason"]
            .as_str()
            .unwrap()
            .contains("20 minutes"),
        "{status}"
    );

    age(61).await?;
    let status = get().await?;
    assert_eq!(
        (
            status["status"].as_str(),
            status["error"]["reason"].as_str()
        ),
        (Some("failed"), Some("stalled")),
        "{status}"
    );
    let changed = store::changed_invocations(
        &pool,
        &owner,
        &[owner.project_id],
        Some(invocation),
        chrono::Utc::now() - chrono::Duration::minutes(5),
        false,
    )
    .await?;
    assert_eq!(
        changed.len(),
        1,
        "reaching the silence deadline is a change subscribers hear about"
    );

    age(1).await?;
    sqlx::query("UPDATE conversation_sessions SET state='ended',ended_reason='replaced',ended_at=now() WHERE conversation_id=$1")
        .bind(invocation).execute(&pool).await?;
    let status = get().await?;
    assert_eq!(status["error"]["reason"], "session_ended", "{status}");
    assert!(
        status["error"]["recovery"]
            .as_str()
            .unwrap()
            .contains("message discovery/<invocationId>?key=<key>")
    );

    // A send in progress ends a lost session itself before starting the next one.
    sqlx::query("UPDATE backend_operations SET state='dispatching' WHERE resource_id=$1")
        .bind(invocation)
        .execute(&pool)
        .await?;
    assert_eq!(get().await?["status"], "working");

    // The ask finishes; a refused follow-up never hides its answer.
    sqlx::query("UPDATE conversation_sessions SET state='active',ended_reason=NULL,ended_at=NULL WHERE conversation_id=$1")
        .bind(invocation).execute(&pool).await?;
    sqlx::query("UPDATE backend_operations SET state='complete' WHERE resource_id=$1")
        .bind(invocation)
        .execute(&pool)
        .await?;
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"message.completed","data":{"message":"Answer"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ],
    )
    .await?;
    let follow_up = |operation: &str, state: &str, minutes: i32| {
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES($1,$2,$3,$4,'agent_message','fixture','{}',$5,now()-make_interval(mins=>$6))")
            .bind(owner.org_id).bind(invocation).bind(owner.actor_id).bind(operation.to_owned()).bind(state.to_owned()).bind(minutes)
            .execute(&pool)
    };
    follow_up("follow-refused", "rejected", 0).await?;
    assert_eq!(get().await?["result"]["text"], "Answer");

    // A follow-up lost long after the answer fails on its own clock, and subscribers hear it.
    age(5 * 60).await?;
    follow_up("follow-lost", "dispatching", 61).await?;
    let status = get().await?;
    assert_eq!(status["error"]["reason"], "not_delivered", "{status}");
    let changed = store::changed_invocations(
        &pool,
        &owner,
        &[owner.project_id],
        Some(invocation),
        chrono::Utc::now() - chrono::Duration::minutes(5),
        false,
    )
    .await?;
    assert_eq!(
        changed.len(),
        1,
        "the lost follow-up's deadline is a change"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_silent_ask_fails_fast_unless_a_call_runs() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_liveness_fast", silent_asks).await
}

/// Ages every record of `invocation` by `minutes`, as if it had been quiet that long.
async fn quiet_for(pool: &PgPool, invocation: Uuid, minutes: i32) -> anyhow::Result<()> {
    for statement in [
        "UPDATE conversation_events SET recorded_at=now()-make_interval(mins=>$2) WHERE conversation_id=$1",
        "UPDATE agent_conversations SET created_at=now()-make_interval(mins=>$2) WHERE id=$1",
        "UPDATE conversation_sessions SET created_at=now()-make_interval(mins=>$2) WHERE conversation_id=$1",
        "UPDATE backend_operations SET updated_at=now()-make_interval(mins=>$2) WHERE resource_id=$1",
    ] {
        sqlx::query(statement)
            .bind(invocation)
            .bind(minutes)
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// A new webhook has no observation of the old answer. Ending the session or reaching
/// a silence deadline revisits it, but only a new turn should send another notification.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_finished_asks_do_not_replay_on_session_end() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_finished_asks", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let (_, ask) = work(&pool, &owner).await?;
        sqlx::query("UPDATE agent_conversations SET runtime_url='http://127.0.0.1:1/' WHERE id=$1")
            .bind(ask).execute(&pool).await?;
        let answer = |text: &str| [
            json!({"type":"message.received"}),
            json!({"type":"message.completed","data":{"message":text}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ];
        transcript(&pool, ask, &answer("First answer")).await?;
        quiet_for(&pool, ask, 20 * 24 * 60).await?;
        let (url, callback) = tests::listen(true).await;
        let sender = Sender::loopback();
        let subscription = || settings::Webhook {
            url: Some(url.clone()),
            authorization: None,
            clear_authorization: false,
            label: None,
            events: vec![DISCOVERY_UPDATED.into()],
            batch: Some(false),
        };
        settings::configure(&state, &owner, subscription(), &sender).await?;
        sqlx::query("UPDATE conversation_sessions SET state='ended',ended_reason='owner_retired',ended_at=now() WHERE conversation_id=$1")
            .bind(ask).execute(&pool).await?;
        tests::sweep_and_settle(&state).await?;
        assert!(callback.seen.lock().unwrap().iter().all(|(_, event, _)| event["name"] != DISCOVERY_UPDATED));

        // A follow-up in this same conversation completes after subscription.
        transcript(&pool, ask, &answer("New answer")).await?;
        tests::sweep_and_settle(&state).await?;
        transcript(&pool, ask, &[json!({"type":"message.received"}), json!({"type":"turn.failed","data":{"message":"fixture"}})]).await?;
        tests::sweep_and_settle(&state).await?;
        // Saving the webhook recreates the subscription inside the sweep's overlap.
        settings::configure(&state, &owner, subscription(), &sender).await?;
        tests::sweep_and_settle(&state).await?;

        // A new cancel after registration is news even if the last transcript event
        // predates the webhook. Its later stop confirmation must not replay it.
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'follow-up','agent_message','fixture','{}','complete')")
            .bind(owner.org_id).bind(ask).bind(owner.actor_id).execute(&pool).await?;
        transcript(&pool, ask, &[json!({"type":"message.received"})]).await?;
        settings::configure(&state, &owner, subscription(), &sender).await?;
        sqlx::query("INSERT INTO conversation_ask_cancellations(conversation_id,ask_operation,cancelled_by,stop) VALUES($1,'follow-up',$2,'sent')")
            .bind(ask).bind(owner.actor_id).execute(&pool).await?;
        tests::sweep_and_settle(&state).await?;
        settings::configure(&state, &owner, subscription(), &sender).await?;
        transcript(&pool, ask, &[json!({"type":"turn.cancelled"})]).await?;
        tests::sweep_and_settle(&state).await?;

        let seen = callback.seen.lock().unwrap();
        let reports: Vec<_> = seen.iter().filter(|(_, event, _)| event["name"] == DISCOVERY_UPDATED)
            .map(|(_, event, _)| &event["data"]).collect();
        assert_eq!(reports.len(), 3, "{reports:?}");
        assert_eq!(reports[0]["result"]["text"], "New answer");
        assert_eq!(reports[1]["change"], "failed");
        assert_eq!(reports[2]["change"], "cancelled");
        assert_eq!(reports[2]["cancellation"]["stopped"], false);
        Ok(())
    }).await
}

/// An ask silent for `SILENT_AFTER` with no call open fails and says how long it was silent;
/// an open tool call keeps it working until the hour; a replaced workspace sandbox fails it
/// at once and says so. Each failure is a change the events sweep reports.
async fn silent_asks(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let (_, invocation) = work(&pool, &owner).await?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database smokes run one at a time.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
        std::env::set_var(
            "STUDIO_BACKEND_CREDENTIALS_JSON",
            json!({"events":{"organizationId":owner.org_id,"tenantId":"tenant-events"}})
                .to_string(),
        );
    }
    let state = scoped(&state, &owner);
    let read = json!({ "invocationId": invocation });
    let get = || external_agents::execute(&state, &owner, "chief.get", &read);
    // Changes since `minutes` ago, after the ask's own last activity.
    let projects = [owner.project_id];
    let changed = |minutes: i64| {
        store::changed_invocations(
            &pool,
            &owner,
            &projects,
            Some(invocation),
            chrono::Utc::now() - chrono::Duration::minutes(minutes),
            false,
        )
    };
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'mcp-invocation-0123456789abcdef0123456789abcdef-start','agent_message','fixture','{}','complete')")
        .bind(owner.org_id).bind(invocation).bind(owner.actor_id).execute(&pool).await?;
    // A finished model step and nothing open.
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"message.received"}),
            json!({"type":"step.started"}),
            json!({"type":"step.completed"}),
        ],
    )
    .await?;

    quiet_for(&pool, invocation, 7).await?;
    let status = get().await?;
    assert_eq!(status["status"], "working", "{status}");
    assert!(
        status["progress"]["stalled"]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("no model or tool call is running")),
        "{status}"
    );

    // Trigger 1: silent past the threshold with nothing open.
    quiet_for(&pool, invocation, 11).await?;
    let status = get().await?;
    assert_eq!(status["status"], "failed", "{status}");
    assert_eq!(status["error"]["reason"], "stalled", "{status}");
    assert!(
        status["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("silent on this ask for 10 minutes")),
        "{status}"
    );
    assert_eq!(
        changed(5).await?.len(),
        1,
        "the silence deadline is a change"
    );

    // Trigger 2: a tool call still running is not failed, even after 30 minutes.
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"step.started"}),
            json!({"type":"actions.requested","data":{"actions":[{"kind":"tool-call","toolName":"bash"}]}}),
        ],
    )
    .await?;
    quiet_for(&pool, invocation, 30).await?;
    let status = get().await?;
    assert_eq!(status["status"], "working", "{status}");
    assert!(
        status["progress"]["stalled"]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("tool call") && r.contains("has not failed")),
        "{status}"
    );
    quiet_for(&pool, invocation, 61).await?;
    let status = get().await?;
    assert_eq!(status["error"]["reason"], "stalled", "{status}");
    assert!(
        status["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("60 minutes while its tool call never finished")),
        "{status}"
    );

    // Trigger 3: the workspace now runs another sandbox than the one the ask's session was
    // bound to, after the ask's last event.
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"action.result"}),
            json!({"type":"step.completed"}),
        ],
    )
    .await?;
    quiet_for(&pool, invocation, 2).await?;
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id) VALUES($1,$2,'active',1,'first')")
        .bind(owner.project_id).bind(owner.org_id).execute(&pool).await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'first','first','http://127.0.0.1:1/sandboxes/first/')")
        .bind(binding).bind(owner.project_id).execute(&pool).await?;
    sqlx::query("UPDATE conversation_sessions SET route_binding=$2 WHERE conversation_id=$1")
        .bind(invocation)
        .bind(binding)
        .execute(&pool)
        .await?;
    assert_eq!(get().await?["status"], "working");
    assert!(
        changed(1).await?.is_empty(),
        "nothing changed in the last minute"
    );
    // A crash or planned in-place restart keeps the sandbox and harness session.
    // Revoking its old route during recovery does not prove the ask was lost.
    for phase in ["lost", "stopping", "suspended", "starting", "active"] {
        sqlx::query("UPDATE team_workspaces SET phase=$2,updated_at=now() WHERE project_id=$1")
            .bind(owner.project_id)
            .bind(phase)
            .execute(&pool)
            .await?;
        sqlx::query(
            "UPDATE team_workspace_bindings SET state='revoked',revoked_at=now() WHERE id=$1",
        )
        .bind(binding)
        .execute(&pool)
        .await?;
        let status = get().await?;
        assert_eq!(status["status"], "working", "{phase}: {status}");
        assert!(
            changed(1).await?.is_empty(),
            "{phase} is not a replacement event"
        );
    }
    // A new generation that kept the sandbox keeps the session: still working.
    sqlx::query("UPDATE team_workspaces SET generation=2,updated_at=now() WHERE project_id=$1")
        .bind(owner.project_id)
        .execute(&pool)
        .await?;
    assert_eq!(get().await?["status"], "working");
    sqlx::query("UPDATE team_workspaces SET generation=3,sandbox_id='second',updated_at=now() WHERE project_id=$1")
        .bind(owner.project_id)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_workspace_bindings SET state='revoked',revoked_at=now() WHERE id=$1")
        .bind(binding)
        .execute(&pool)
        .await?;
    let status = get().await?;
    assert_eq!(status["error"]["reason"], "sandbox_replaced", "{status}");
    assert!(
        status["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("sandbox was replaced")),
        "{status}"
    );
    assert_eq!(changed(1).await?.len(), 1, "the replacement is a change");

    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_ask_resumes_after_its_workspace_restarts() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_restart", resumed_ask).await
}

async fn resumed_ask(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let (_, invocation) = work(&pool, &owner).await?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database smokes run one at a time.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
        std::env::set_var(
            "STUDIO_BACKEND_CREDENTIALS_JSON",
            json!({"events":{"organizationId":owner.org_id,"tenantId":"tenant-events"}})
                .to_string(),
        );
    }
    let state = scoped(&state, &owner);
    let read = json!({"invocationId":invocation});
    let get = || external_agents::execute(&state, &owner, "chief.get", &read);
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'mcp-invocation-0123456789abcdef0123456789abcdef-start','agent_message','fixture','{}','complete')")
        .bind(owner.org_id).bind(invocation).bind(owner.actor_id).execute(&pool).await?;
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"message.received"}),
            json!({"type":"step.started"}),
        ],
    )
    .await?;
    quiet_for(&pool, invocation, 3).await?;
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id) VALUES($1,$2,'active',160,'durable-workspace')")
        .bind(owner.project_id).bind(owner.org_id).execute(&pool).await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,160,'durable-workspace','durable-workspace','http://127.0.0.1:1/sandboxes/durable-workspace/')")
        .bind(binding).bind(owner.project_id).execute(&pool).await?;
    sqlx::query("UPDATE conversation_sessions SET route_binding=$2 WHERE conversation_id=$1")
        .bind(invocation)
        .bind(binding)
        .execute(&pool)
        .await?;
    for phase in ["lost", "starting", "active"] {
        sqlx::query("UPDATE team_workspaces SET phase=$2,updated_at=now() WHERE project_id=$1")
            .bind(owner.project_id)
            .bind(phase)
            .execute(&pool)
            .await?;
        let status = get().await?;
        assert_eq!(status["status"], "working", "{phase}: {status}");
    }
    // The original session returns its answer without a second delivery.
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"step.completed"}),
            json!({"type":"message.completed","data":{"message":"Answer after restart"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ],
    )
    .await?;
    let status = get().await?;
    assert_eq!(status["status"], "completed", "{status}");
    assert_eq!(status["result"]["text"], "Answer after restart", "{status}");
    let session: (i64, String) = sqlx::query_as(
        "SELECT generation,harness_session_id FROM conversation_sessions WHERE conversation_id=$1",
    )
    .bind(invocation)
    .fetch_one(&pool)
    .await?;
    assert_eq!(session, (1, "fixture-session".into()));
    Ok(())
}
