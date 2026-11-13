//! PostgreSQL contract probe, not a model, client or in-sandbox minion scenario.
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_ordered_delivery_and_authorized_recovery() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("team_order", 8).await?;
    let result = exercise(&schema.pool(), "test-only".into()).await;
    schema.drop().await?;
    result
}

async fn exercise(pool: &PgPool, url: String) -> anyhow::Result<()> {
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
            installation: "delivery-contract".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Delivery contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    let threads = [Uuid::new_v4(), Uuid::new_v4()];
    for thread in threads {
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Delivery','Contract')").bind(thread).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant.id).execute(&mut *tx).await?;
    }
    let legacy = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'legacy message')")
        .bind(legacy)
        .bind(threads[0])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // This fixture now models a separately reconciled historical receipt.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE id=$1")
        .bind(legacy)
        .execute(pool)
        .await?;
    let mut tx = pool.begin().await?;
    // Reverse UUID order deliberately; admission sequence must determine delivery.
    let first = Uuid::from_u128(3);
    let second = Uuid::from_u128(1);
    let independent = Uuid::from_u128(2);
    for (delivery, thread) in [
        (first, threads[0]),
        (second, threads[0]),
        (independent, threads[1]),
    ] {
        sqlx::query(
            "INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'immutable message')",
        )
        .bind(delivery)
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut owner = pool.begin().await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(&mut *owner)
            .await?
            .get::<Uuid, _>("id"),
        first
    );
    let mut competitor = pool.begin().await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(&mut *competitor)
            .await?
            .get::<Uuid, _>("id"),
        independent
    );
    competitor.rollback().await?;
    // Releasing an uncommitted claim models a disconnected worker before admission.
    owner.rollback().await?;
    let mut recovered = pool.begin().await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(&mut *recovered)
            .await?
            .get::<Uuid, _>("id"),
        first
    );
    recovered.rollback().await?;
    // A held delivery with a lower sequence must not starve a newer thread once it
    // is due again: the dispatcher serves the longest-waiting due delivery first.
    sqlx::query("UPDATE team_deliveries SET next_attempt_at=now()+interval '1 hour' WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(pool)
            .await?
            .get::<Uuid, _>("id"),
        independent,
        "a held delivery does not block a newer thread"
    );
    sqlx::query("UPDATE team_deliveries SET next_attempt_at=now() WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(pool)
            .await?
            .get::<Uuid, _>("id"),
        independent,
        "a re-held delivery with a lower sequence does not starve a newer thread"
    );
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE id=$1")
        .bind(independent)
        .execute(pool)
        .await?;
    // An agent that is restarting did not receive the message. However long that lasts,
    // the delivery keeps its whole retry budget and the thread is not blocked.
    for _ in 0..=DELIVERY_ATTEMPTS {
        let mut tx = pool.begin().await?;
        hold_for_unreachable_agent(&mut tx, first).await?;
        tx.commit().await?;
    }
    let held = sqlx::query(
        "SELECT d.state,d.attempts,d.failure_code,d.next_attempt_at>now() AS waiting,w.state AS work FROM team_deliveries d JOIN team_work w ON w.thread_id=d.thread_id WHERE d.id=$1",
    )
    .bind(first)
    .fetch_one(pool)
    .await?;
    assert_eq!(held.get::<String, _>("state"), "queued");
    assert_eq!(held.get::<i32, _>("attempts"), 0);
    assert_eq!(
        held.get::<Option<String>, _>("failure_code").as_deref(),
        Some("agent_unreachable")
    );
    assert!(held.get::<bool, _>("waiting"));
    assert_ne!(held.get::<String, _>("work"), "blocked");
    for attempt in 1..=DELIVERY_ATTEMPTS {
        let mut tx = pool.begin().await?;
        record_transient_failure(&mut tx, first, threads[0]).await?;
        tx.commit().await?;
        let row = sqlx::query("SELECT state,attempts FROM team_deliveries WHERE id=$1")
            .bind(first)
            .fetch_one(pool)
            .await?;
        assert_eq!(row.get::<i32, _>("attempts"), attempt);
        assert_eq!(
            row.get::<String, _>("state"),
            if attempt == DELIVERY_ATTEMPTS {
                "exhausted"
            } else {
                "queued"
            }
        );
        assert!(
            sqlx::query(NEXT_DELIVERY)
                .fetch_optional(pool)
                .await?
                .is_none(),
            "delayed/exhausted predecessor blocks its successor"
        );
    }
    let snapshot = status(&state, actor, org, threads[0]).await?;
    assert!(
        snapshot["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == first.to_string() && d["state"] == "exhausted")
    );
    assert!(!snapshot.to_string().contains("immutable message"));
    let retry = json!({"threadId":threads[0],"deliveryId":first,"operationId":"retry-1"});
    let unauthorized_actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Unprivileged teammate')")
        .bind(unauthorized_actor)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(unauthorized_actor)
        .execute(pool)
        .await?;
    let unauthorized = Grant {
        id: Uuid::new_v4(),
        actor_id: unauthorized_actor,
        ..grant.clone()
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract denied',$5,now()+interval '1 hour')")
        .bind(unauthorized.id).bind(unauthorized_actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await?;
    assert!(
        external(&state, &unauthorized, "team.retry", &retry)
            .await
            .is_err()
    );
    let outside_scope = Grant {
        project_id: Uuid::new_v4(),
        ..grant.clone()
    };
    assert!(
        external(&state, &outside_scope, "team.retry", &retry)
            .await
            .is_err()
    );
    external(&state, &grant, "team.retry", &retry).await?;
    // A replay cannot refill a retry budget after another failed attempt.
    let mut tx = pool.begin().await?;
    record_transient_failure(&mut tx, first, threads[0]).await?;
    tx.commit().await?;
    external(&state, &grant, "team.retry", &retry).await?;
    let baseline: i32 =
        sqlx::query_scalar("SELECT retry_after_attempt FROM team_deliveries WHERE id=$1")
            .bind(first)
            .fetch_one(pool)
            .await?;
    assert_eq!(baseline, DELIVERY_ATTEMPTS);
    let changed = json!({"threadId":threads[0],"deliveryId":second,"operationId":"retry-1"});
    assert!(matches!(
        external(&state, &grant, "team.retry", &changed).await,
        Err(AppError::Conflict(_))
    ));
    // A blocked predecessor cannot be skipped or revived using transient recovery.
    sqlx::query("UPDATE team_deliveries SET state='blocked' WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    assert!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_optional(pool)
            .await?
            .is_none()
    );
    let retry2 = json!({"threadId":threads[0],"deliveryId":first,"operationId":"retry-2"});
    assert!(matches!(
        external(&state, &grant, "team.retry", &retry2).await,
        Err(AppError::Conflict(_))
    ));
    // Completed work stays completed: a late retry cannot re-queue it.
    sqlx::query("UPDATE team_deliveries SET state='exhausted' WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(threads[0])
        .execute(pool)
        .await?;
    let late = json!({"threadId":threads[0],"deliveryId":first,"operationId":"retry-late"});
    assert!(matches!(
        external(&state, &grant, "team.retry", &late).await,
        Err(AppError::Conflict(_))
    ));
    let (work_state, delivery_state): (String, String) = sqlx::query_as(
        "SELECT w.state,d.state FROM team_work w JOIN team_deliveries d ON d.thread_id=w.thread_id WHERE d.id=$1",
    )
    .bind(first)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        (work_state.as_str(), delivery_state.as_str()),
        ("completed", "exhausted")
    );
    // Failed work: only its latest delivery is retried, on a new session.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1")
        .bind(threads[0])
        .execute(pool)
        .await?;
    let conversation: Uuid = sqlx::query_scalar(
        "UPDATE team_work SET state='failed' WHERE thread_id=$1 RETURNING conversation_id",
    )
    .bind(threads[0])
    .fetch_one(pool)
    .await?;
    sqlx::query("UPDATE agent_conversations SET harness_session_id='failed-session' WHERE id=$1")
        .bind(conversation)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'failed-session')")
        .bind(conversation)
        .execute(pool)
        .await?;
    exercise_retry_permissions(&state, &grant, threads[0], second, conversation).await?;
    let earlier = json!({"threadId":threads[0],"deliveryId":first,"operationId":"retry-3"});
    assert!(matches!(
        external(&state, &grant, "team.retry", &earlier).await,
        Err(AppError::Conflict(_))
    ));
    let latest = json!({"threadId":threads[0],"deliveryId":second,"operationId":"retry-4"});
    external(&state, &grant, "team.retry", &latest).await?;
    let (work_state, session_state, harness): (String, String, Option<String>) = sqlx::query_as(
        "SELECT w.state,s.state,c.harness_session_id FROM team_work w JOIN agent_conversations c ON c.id=w.conversation_id JOIN conversation_sessions s ON s.conversation_id=c.id WHERE w.thread_id=$1",
    )
    .bind(threads[0])
    .fetch_one(pool)
    .await?;
    assert_eq!(
        (work_state.as_str(), session_state.as_str(), harness),
        ("queued", "ended", None)
    );
    // The message goes out again as a new delivery: a replayed ID would return the
    // stored receipt without reaching the new session.
    let resent: (Uuid, String) = sqlx::query_as(
        "SELECT id,text FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(threads[0])
    .fetch_one(pool)
    .await?;
    let original: String = sqlx::query_scalar("SELECT text FROM team_deliveries WHERE id=$1")
        .bind(second)
        .fetch_one(pool)
        .await?;
    assert_ne!(resent.0, second);
    assert_eq!(resent.1, original);
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM team_deliveries WHERE thread_id=$1")
            .bind(threads[0])
            .fetch_one(pool)
            .await
    };
    let before = count().await?;
    external(&state, &grant, "team.retry", &latest).await?;
    assert_eq!(count().await?, before, "a replayed retry adds no delivery");
    sqlx::query("DELETE FROM team_deliveries WHERE id=$1")
        .bind(resent.0)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_deliveries SET state='queued',next_attempt_at=now() WHERE id=$1")
        .bind(second)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_deliveries SET state='blocked' WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    // Failed work after a lost environment, as seen live: the member's message was
    // delivered, System's continuation was then blocked sending to the failed session,
    // and a later recovery queued another. Retrying the latest delivery, the one the
    // thread's attention offers, sends both continuations to a new session in order;
    // the member's message is neither withdrawn nor sent again.
    let recovered = threads[1];
    let member = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,origin_grant_id,operation_id,state,attempts) VALUES($1,$2,'member follow-up',$3,$4,'follow-up-1','delivered',1)")
        .bind(member).bind(recovered).bind(actor).bind(grant.id).execute(pool).await?;
    // Each continuation names the recovery it reports, as Studio writes them.
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',3,'sandbox-b','tm-recovered')")
        .bind(recovered).execute(pool).await?;
    for (generation, sandbox) in [(2_i64, "sandbox-a"), (3, "sandbox-b")] {
        sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,sandbox_id,restarted,lost_at,capture_window_seconds,capture_bound_seconds,within_bound) VALUES($1,$2,$3,$4,false,now(),0,120,true)")
            .bind(recovered).bind(generation).bind(generation - 1).bind(sandbox).execute(pool).await?;
    }
    let lost = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,recovery_generation,state,attempts,failure_code) VALUES($1,$2,'System replaced this thread''s environment after generation 1',2,'blocked',1,'authority_or_session')")
        .bind(lost).bind(recovered).execute(pool).await?;
    let pending = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,recovery_generation) VALUES($1,$2,'System restarted this thread''s environment after generation 2',3)")
        .bind(pending).bind(recovered).execute(pool).await?;
    let conversation: Uuid = sqlx::query_scalar(
        "UPDATE team_work SET state='failed' WHERE thread_id=$1 RETURNING conversation_id",
    )
    .bind(recovered)
    .fetch_one(pool)
    .await?;
    sqlx::query("UPDATE agent_conversations SET harness_session_id='lost-session' WHERE id=$1")
        .bind(conversation)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'lost-session')")
        .bind(conversation)
        .execute(pool)
        .await?;
    let offered: Uuid = sqlx::query_scalar("SELECT id FROM team_deliveries WHERE thread_id=$1 AND state<>'withdrawn' ORDER BY sequence DESC LIMIT 1")
        .bind(recovered).fetch_one(pool).await?;
    assert_eq!(offered, pending);
    let deliveries = || async {
        sqlx::query_as::<_, (Uuid, String, String, Option<String>, Option<Uuid>)>(
            "SELECT id,state,text,failure_code,origin_actor_id FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
        )
        .bind(recovered)
        .fetch_all(pool)
        .await
    };
    let before = deliveries().await?;
    let after_recovery =
        json!({"threadId":recovered,"deliveryId":offered,"operationId":"retry-recovered"});
    external(&state, &grant, "team.retry", &after_recovery).await?;
    let (work_state, session_state, harness): (String, String, Option<String>) = sqlx::query_as(
        "SELECT w.state,s.state,c.harness_session_id FROM team_work w JOIN agent_conversations c ON c.id=w.conversation_id JOIN conversation_sessions s ON s.conversation_id=c.id WHERE w.thread_id=$1",
    )
    .bind(recovered)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        (work_state.as_str(), session_state.as_str(), harness),
        ("queued", "ended", None)
    );
    let after = deliveries().await?;
    let states: Vec<(Uuid, &str, Option<&str>)> = after
        .iter()
        .map(|(id, state, _, code, _)| (*id, state.as_str(), code.as_deref()))
        .collect();
    assert_eq!(
        &states[states.len() - 3..],
        [
            (member, "delivered", None),
            (lost, "queued", None),
            (pending, "queued", None)
        ],
        "the continuations go to the new session, and nothing is withdrawn or added"
    );
    assert_eq!(after.len(), before.len());
    assert_eq!(
        after.iter().find(|d| d.0 == member),
        before.iter().find(|d| d.0 == member),
        "the member's message is untouched"
    );
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(pool)
            .await?
            .get::<Uuid, _>("id"),
        lost,
        "the earlier continuation is sent first"
    );
    external(&state, &grant, "team.retry", &after_recovery).await?;
    assert_eq!(
        deliveries().await?.len(),
        before.len(),
        "a replayed retry adds no delivery"
    );
    // An answer reaches the delivery agent's conversation, which members read, naming
    // who answered by display name and the question by its text, never by id.
    let question = Uuid::new_v4();
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-region','Which region ships first?',$3)")
        .bind(question).bind(recovered).bind(actor).execute(pool).await?;
    let answer = json!({"threadId":recovered,"questionId":question,"operationId":"answer-region","answer":"EU"});
    external(&state, &grant, "team.answer", &answer).await?;
    let answered: String =
        sqlx::query_scalar("SELECT text FROM team_deliveries WHERE question_id=$1")
            .bind(question)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        answered,
        "Delivery contract answered the question \"Which region ships first?\": EU. Continue the same work; this answer is clarification, not product acceptance."
    );
    sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
        .bind(grant.id)
        .execute(pool)
        .await?;
    assert!(
        external(&state, &grant, "team.retry", &retry)
            .await
            .is_err()
    );
    // Only durable admission of the predecessor releases the next position.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(pool)
            .await?
            .get::<Uuid, _>("id"),
        second
    );
    // A lost receipt must not disappear when recovery supersedes unsent notices.
    for (operation_state, work_state, restored) in [
        ("unknown", "blocked", true),
        ("dispatching", "running", true),
        ("complete", "running", true),
        ("rejected", "running", false),
        ("unknown", "stopped", false),
    ] {
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
            .bind(recovered)
            .bind(work_state)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE team_deliveries SET state='withdrawn',failure_code='superseded',recovery_generation=2 WHERE id=$1")
            .bind(lost).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) SELECT org_id,conversation_id,actor_id,$2,'agent_message','fixture','{}',$3 FROM team_work WHERE thread_id=$1")
            .bind(recovered).bind(format!("team:{lost}")).bind(operation_state).execute(&mut *tx).await?;
        restore_uncertain_continuations(&mut tx).await?;
        let status: String = sqlx::query_scalar("SELECT state FROM team_deliveries WHERE id=$1")
            .bind(lost)
            .fetch_one(&mut *tx)
            .await?;
        assert_eq!(status, if restored { "queued" } else { "withdrawn" });
        let receipt_state: String =
            sqlx::query_scalar("SELECT state FROM backend_operations WHERE operation_id=$1")
                .bind(format!("team:{lost}"))
                .fetch_one(&mut *tx)
                .await?;
        assert_eq!(
            receipt_state, operation_state,
            "recovery preserves the receipt"
        );
        tx.rollback().await?;
    }
    exercise_thread_permissions(&state, &grant).await?;
    Ok(())
}

async fn exercise_retry_permissions(
    state: &AppState,
    owner: &Grant,
    thread: Uuid,
    delivery: Uuid,
    conversation: Uuid,
) -> anyhow::Result<()> {
    let pool = &state.pool;
    for (label, roles, can_execute) in [
        ("Viewer", &["Viewer"][..], false),
        ("Commenter", &["Commenter"][..], false),
        ("Release manager", &["Release manager"][..], false),
        ("Executor", &["Executor"][..], true),
        ("Editor+Executor", &["Editor", "Executor"][..], true),
    ] {
        let member = Grant {
            id: Uuid::new_v4(),
            actor_id: Uuid::new_v4(),
            ..owner.clone()
        };
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(member.actor_id)
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(member.org_id)
            .bind(member.actor_id)
            .execute(&mut *tx)
            .await?;
        for role in roles {
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name=$5")
                .bind(Uuid::new_v4()).bind(member.org_id).bind(member.project_id)
                .bind(member.actor_id).bind(role).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '1 hour')")
            .bind(member.id).bind(member.actor_id).bind(member.org_id).bind(member.project_id)
            .bind(label).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        let snapshot = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_build_object(
                    'work', (SELECT to_jsonb(w) FROM team_work w WHERE thread_id=$1),
                    'conversation', (SELECT to_jsonb(c) FROM agent_conversations c WHERE id=$2),
                    'sessions', (SELECT jsonb_agg(to_jsonb(s) ORDER BY generation) FROM conversation_sessions s WHERE conversation_id=$2),
                    'deliveries', (SELECT jsonb_agg(to_jsonb(d) ORDER BY sequence) FROM team_deliveries d WHERE thread_id=$1),
                    'retries', (SELECT jsonb_agg(to_jsonb(r) ORDER BY actor_id,operation_id) FROM team_delivery_retries r WHERE thread_id=$1)
                )",
            )
            .bind(thread).bind(conversation).fetch_one(pool).await
        };
        let before = snapshot().await?;
        let retry = json!({"threadId":thread,"deliveryId":delivery,"operationId":"role-retry"});
        let result = external(state, &member, "team.retry", &retry).await;
        if !can_execute {
            assert!(matches!(result, Err(AppError::Forbidden)), "{label}");
            assert_eq!(
                snapshot().await?,
                before,
                "{label} cannot mutate failed work"
            );
            continue;
        }
        result?;
        let (work_state, session_state, harness): (String, String, Option<String>) =
            sqlx::query_as("SELECT w.state,s.state,c.harness_session_id FROM team_work w JOIN agent_conversations c ON c.id=w.conversation_id JOIN conversation_sessions s ON s.conversation_id=c.id WHERE w.thread_id=$1")
                .bind(thread).fetch_one(pool).await?;
        assert_eq!(
            (work_state.as_str(), session_state.as_str(), harness),
            ("queued", "ended", None),
            "{label} retries failed work on a new session"
        );
        let (resent, resent_state, same_text): (Uuid, String, bool) = sqlx::query_as(
            "SELECT id,state,text=(SELECT text FROM team_deliveries WHERE id=$2) FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(thread).bind(delivery).fetch_one(pool).await?;
        assert_ne!(resent, delivery, "{label} queues a new delivery");
        assert_eq!(resent_state, "queued", "{label}");
        assert!(same_text, "{label} preserves the failed delivery's message");
        let receipt: (Uuid, Uuid, Uuid) = sqlx::query_as(
            "SELECT actor_id,grant_id,delivery_id FROM team_delivery_retries WHERE thread_id=$1 AND actor_id=$2 AND operation_id='role-retry'",
        )
        .bind(thread).bind(member.actor_id).fetch_one(pool).await?;
        assert_eq!(receipt, (member.actor_id, member.id, delivery), "{label}");
        if roles == ["Executor"] {
            let before_message = snapshot().await?;
            let message =
                json!({"threadId":thread,"operationId":"executor-message","message":"Not allowed"});
            assert!(matches!(
                external(state, &member, "team.message", &message).await,
                Err(AppError::Forbidden)
            ));
            assert_eq!(
                snapshot().await?,
                before_message,
                "execute without comment cannot append a message"
            );
        }
        // Restore this failed-session fixture for the next role and existing recovery checks.
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM team_deliveries WHERE id=$1")
            .bind(resent)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM team_delivery_retries WHERE thread_id=$1 AND actor_id=$2 AND operation_id='role-retry'")
            .bind(thread).bind(member.actor_id).execute(&mut *tx).await?;
        sqlx::query("UPDATE team_work SET state='failed' WHERE thread_id=$1")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE agent_conversations SET harness_session_id='failed-session' WHERE id=$1",
        )
        .bind(conversation)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE conversation_sessions SET state='active',ended_reason=NULL,ended_at=NULL WHERE conversation_id=$1")
            .bind(conversation).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn exercise_thread_permissions(state: &AppState, owner: &Grant) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let pool = &state.pool;
    let owner = Grant {
        id: Uuid::new_v4(),
        ..owner.clone()
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Thread permission owner',$5,now()+interval '1 hour')")
        .bind(owner.id).bind(owner.actor_id).bind(owner.org_id).bind(owner.project_id)
        .bind(Uuid::new_v4().to_string()).execute(pool).await?;
    for (role, roles, can_read, can_comment, can_execute) in [
        ("Viewer", &["Viewer"][..], true, false, false),
        ("Commenter", &["Commenter"][..], true, true, false),
        ("Executor", &["Executor"][..], true, false, true),
        (
            "Commenter+Executor",
            &["Commenter", "Executor"][..],
            true,
            true,
            true,
        ),
        (
            "Release manager",
            &["Release manager"][..],
            true,
            false,
            false,
        ),
        (
            "Organization administrator",
            &["Organization administrator"][..],
            false,
            false,
            false,
        ),
    ] {
        let member = Grant {
            id: Uuid::new_v4(),
            actor_id: Uuid::new_v4(),
            ..owner.clone()
        };
        let thread = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        let start_thread = Uuid::new_v4();
        let question = Uuid::new_v4();
        let delivery = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(member.actor_id)
            .bind(role)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(member.org_id)
            .bind(member.actor_id)
            .execute(&mut *tx)
            .await?;
        for granted_role in roles {
            let resource = if *granted_role == "Organization administrator" {
                member.org_id
            } else {
                member.project_id
            };
            let granted = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name=$5")
                .bind(Uuid::new_v4()).bind(member.org_id).bind(resource)
                .bind(member.actor_id).bind(granted_role).execute(&mut *tx).await?;
            assert_eq!(granted.rows_affected(), 1, "{granted_role} exists");
        }
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '1 hour')")
            .bind(member.id).bind(member.actor_id).bind(member.org_id).bind(member.project_id)
            .bind(role).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id)
            .bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Permissions','Permission boundary')")
            .bind(thread).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(owner.org_id).bind(thread).bind(owner.project_id)
            .bind(owner.actor_id).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
            .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(conversation)
            .bind(owner.actor_id).bind(owner.id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
            .bind(start_thread).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Start permissions','Permission boundary')")
            .bind(start_thread).execute(&mut *tx).await?;
        if can_execute {
            let isolated = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
                .bind(isolated).bind(member.org_id).bind(member.project_id).bind(member.actor_id)
                .execute(&mut *tx).await?;
            state
                .authz
                .grant_owner_in_tx(&mut tx, member.org_id, isolated, member.actor_id)
                .await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,isolated) VALUES($1,$2,$3,$4,$5,true)")
                .bind(isolated).bind(member.org_id).bind(member.project_id).bind(member.actor_id)
                .bind(format!("team:{start_thread}")).execute(&mut *tx).await?;
        }
        sqlx::query(
            "INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'Shared delivery')",
        )
        .bind(delivery)
        .bind(thread)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-permission','Which region?',$3)")
            .bind(question).bind(thread).bind(member.actor_id).execute(&mut *tx).await?;
        tx.commit().await?;
        if role == "Organization administrator" {
            state
                .authz
                .check(member.actor_id, member.org_id, member.org_id, "manage_org")
                .await?;
        }
        let snapshot = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_build_object(
                    'work', (SELECT to_jsonb(w) FROM team_work w WHERE thread_id=$1),
                    'conversation', (SELECT to_jsonb(c) FROM agent_conversations c WHERE id=$2),
                    'deliveries', (SELECT jsonb_agg(to_jsonb(d) ORDER BY sequence) FROM team_deliveries d WHERE thread_id=$1),
                    'questions', (SELECT jsonb_agg(to_jsonb(q) ORDER BY id) FROM team_questions q WHERE thread_id=$1),
                    'messages', (SELECT jsonb_agg(to_jsonb(m) ORDER BY id) FROM workspace_messages m WHERE thread_id=$1),
                    'start_work', (SELECT to_jsonb(w) FROM team_work w WHERE thread_id=$3),
                    'start_deliveries', (SELECT jsonb_agg(to_jsonb(d) ORDER BY sequence) FROM team_deliveries d WHERE thread_id=$3),
                    'start_environment', (SELECT to_jsonb(e) FROM team_delivery_environments e WHERE thread_id=$3)
                )",
            ).bind(thread).bind(conversation).bind(start_thread).fetch_one(pool).await
        };
        let before = snapshot().await?;
        let questions = pending_questions(state, &member, thread).await;
        let deliveries = external(state, &member, "team.get", &json!({"threadId":thread})).await;
        if can_read {
            assert_eq!(
                questions.with_context(|| format!("{role} pending_questions"))?["questions"][0]["id"],
                question.to_string(),
                "{role}"
            );
            let delivery_id = delivery.to_string();
            assert!(
                deliveries.with_context(|| format!("{role} team.get"))?["deliveries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["id"] == delivery_id),
                "{role} reads the stored delivery"
            );
        } else {
            assert!(matches!(questions, Err(AppError::Forbidden)), "{role}");
            assert!(matches!(deliveries, Err(AppError::Forbidden)), "{role}");
        }
        assert_eq!(snapshot().await?, before, "{role} reads do not mutate work");
        let before = snapshot().await?;
        let started = external(state, &member, "team.start", &json!({
            "threadId":start_thread,"operationId":"start-permission","message":"Continue the work"
        })).await;
        if can_execute {
            assert_eq!(
                started.with_context(|| format!("{role} team.start"))?["state"],
                "queued",
                "{role}"
            );
            let stored: (Uuid, Uuid, String, String) = sqlx::query_as("SELECT w.actor_id,w.grant_id,d.text,e.provider FROM team_work w JOIN team_deliveries d ON d.thread_id=w.thread_id JOIN team_delivery_environments e ON e.thread_id=w.thread_id WHERE w.thread_id=$1")
                .bind(start_thread).fetch_one(pool).await?;
            assert_eq!(stored.0, member.actor_id, "{role}");
            assert_eq!(stored.1, member.id, "{role}");
            assert_eq!(stored.2, "Continue the work", "{role}");
            assert_eq!(stored.3, "openshell", "{role}");
        } else {
            assert!(matches!(started, Err(AppError::Forbidden)), "{role}");
            assert_eq!(snapshot().await?, before, "{role} cannot start work");
        }
        for (operation, args) in [
            (
                "team.message",
                json!({"threadId":thread,"operationId":"message-permission","message":"Use the EU region"}),
            ),
            (
                "team.answer",
                json!({"threadId":thread,"questionId":question,"operationId":"answer-permission","answer":"EU"}),
            ),
        ] {
            let before = snapshot().await?;
            let result = external(state, &member, operation, &args).await;
            // Bot steering requires comment and execute; an assigned answer requires comment.
            let allowed = can_comment && (operation != "team.message" || can_execute);
            if allowed {
                result.with_context(|| format!("{role} {operation}"))?;
                let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id=$2 AND origin_grant_id=$3 AND operation_id=$4")
                    .bind(thread).bind(member.actor_id).bind(member.id)
                    .bind(args["operationId"].as_str().unwrap()).fetch_one(pool).await?;
                assert_eq!(stored, 1, "{role} {operation} persists attributed delivery");
                if operation == "team.answer" {
                    let answer: (String, Uuid) =
                        sqlx::query_as("SELECT answer,answered_by FROM team_questions WHERE id=$1")
                            .bind(question)
                            .fetch_one(pool)
                            .await?;
                    assert_eq!(answer, ("EU".into(), member.actor_id), "{role}");
                }
            } else {
                assert!(
                    matches!(result, Err(AppError::Forbidden)),
                    "{role} {operation}"
                );
                assert_eq!(
                    snapshot().await?,
                    before,
                    "{role} {operation} changes nothing"
                );
            }
        }
        let before = snapshot().await?;
        let result = external(
            state,
            &member,
            "team.stop",
            &json!({
                "threadId":thread,"operationId":"stop-permission"
            }),
        )
        .await;
        if can_execute {
            assert_eq!(
                result.with_context(|| format!("{role} team.stop"))?["state"],
                "stopped",
                "{role}"
            );
            let stored: (String, bool) = sqlx::query_as("SELECT w.state,NOT EXISTS(SELECT 1 FROM team_deliveries d WHERE d.thread_id=w.thread_id AND d.state='queued') FROM team_work w WHERE w.thread_id=$1")
                .bind(thread).fetch_one(pool).await?;
            assert_eq!(
                stored,
                ("stopped".into(), true),
                "{role} stops queued delivery"
            );
        } else {
            assert!(matches!(result, Err(AppError::Forbidden)), "{role}");
            assert_eq!(snapshot().await?, before, "{role} cannot stop work");
        }
    }
    Ok(())
}
