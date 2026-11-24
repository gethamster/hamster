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
