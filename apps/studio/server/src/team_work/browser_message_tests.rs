//! PostgreSQL contract probe: a member's message from Studio's thread composer
//! steers the thread's delivery agent under the member's own authority.
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_studio_thread_message_steers_its_delivery_agent() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("team_browser_message", 8).await?;
    let result = exercise(&schema.pool(), "test-only".into()).await;
    schema.drop().await?;
    result
}

async fn deliveries(pool: &PgPool, thread: Uuid) -> anyhow::Result<Vec<(Uuid, String, String)>> {
    Ok(sqlx::query_as(
        "SELECT origin_actor_id,text,state FROM team_deliveries WHERE thread_id=$1 AND origin_grant_id IS NULL AND origin_actor_id IS NOT NULL ORDER BY sequence",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?)
}

/// Studio's state for a contract probe on `pool`, with no provider configured.
pub(super) async fn contract_state(pool: &PgPool, url: String) -> anyhow::Result<AppState> {
    Ok(AppState {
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
            installation: "browser-message-contract".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    })
}

async fn exercise(pool: &PgPool, url: String) -> anyhow::Result<()> {
    let state = contract_state(pool, url).await?;
    let (owner, executor, commenter) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    for (user, name) in [
        (owner, "Owner"),
        (executor, "Executor"),
        (commenter, "Commenter"),
    ] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    for member in [executor, commenter] {
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
    }
    // An invited member is a Contributor; the commenter holds the custom Editor role and may
    // only edit and comment.
    crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, executor)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
        .bind(Uuid::new_v4()).bind(org).bind(commenter).execute(&mut *tx).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(owner).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    let (thread, conversation, discussion) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4),($6,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(owner).bind(conversation).bind(discussion).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Delivery','Contract')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO workspace_discussions(id,thread_id,title) VALUES($1,$2,'Palette')")
        .bind(discussion)
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    // The delivery agent's conversation is isolated from the thread's Chief conversation.
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,isolated,application_id) VALUES($1,$2,$3,$4,$5,true,'system-agent')")
        .bind(conversation).bind(org).bind(project).bind(owner).bind(format!("team:{thread}")).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','ready')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant).execute(&mut *tx).await?;
    tx.commit().await?;
    let projected = json!({"id":thread});
    let send = |actor: Uuid, payload: Value, op: &'static str| {
        let (state, projected) = (state.clone(), projected.clone());
        async move {
            crate::integrations::dispatch_human(&state, actor, &projected, "message", &payload, op)
                .await
        }
    };

    // A member who may execute the thread steers its delivery agent.
    send(executor, json!({"text":"Use the blue palette."}), "steer-1").await?;
    let queued = deliveries(pool, thread).await?;
    assert_eq!(
        queued,
        [(executor, "Use the blue palette.".into(), "queued".into())]
    );
    let lifecycle: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert_eq!(lifecycle, "queued", "the parked agent is woken");
    // A retried submission is the same message, not a second one.
    send(executor, json!({"text":"Use the blue palette."}), "steer-1").await?;
    assert_eq!(
        deliveries(pool, thread).await?.len(),
        1,
        "replay queues once"
    );

    // While the agent's question is open the composer talks to Chief, which this fixture
    // has not configured, and queues nothing.
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'q-open','Which palette?',$3)")
        .bind(Uuid::new_v4()).bind(thread).bind(owner).execute(pool).await?;
    let asked = send(executor, json!({"text":"Blue."}), "steer-q").await;
    assert!(
        matches!(&asked, Err(AppError::Unavailable(m)) if m.contains("Chief")),
        "{asked:?}"
    );
    sqlx::query("DELETE FROM team_questions WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    assert_eq!(deliveries(pool, thread).await?.len(), 1);

    // A member who may only comment is refused and queues nothing.
    let refused = send(commenter, json!({"text":"Ship it as is."}), "steer-2").await;
    let refused = refused.expect_err("a commenter cannot steer the delivery agent");
    assert!(
        matches!(
            &refused,
            AppError::ThreadMessagePermission {
                permission: Some("execute"),
                message_committed: false,
            }
        ),
        "{refused:?}"
    );
    use axum::response::IntoResponse;
    assert_eq!(refused.to_string(), AppError::Forbidden.to_string());
    let response = refused.into_response();
    let forbidden = AppError::Forbidden.into_response();
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
    assert_eq!(response.status(), forbidden.status());
    assert_eq!(
        axum::body::to_bytes(response.into_body(), usize::MAX).await?,
        axum::body::to_bytes(forbidden.into_body(), usize::MAX).await?,
        "typed permission context must not change the public error body"
    );
    assert_eq!(deliveries(pool, thread).await?.len(), 1);

    // A discussion message still goes to Chief, which this fixture has not configured,
    // and queues no delivery.
    let discussed = send(
        executor,
        json!({"text":"Which palette reads better?","resourceId":discussion}),
        "discuss-1",
    )
    .await;
    assert!(
        matches!(&discussed, Err(AppError::Unavailable(m)) if m.contains("Chief")),
        "{discussed:?}"
    );
    assert_eq!(deliveries(pool, thread).await?.len(), 1);

    // A message forwarded from a discussion carries its provenance and goes to Chief too,
    // even from a member who may only comment.
    let forwarded = send(
        commenter,
        json!({"text":"Which palette reads better?","provenance":{"sourceId":discussion,"destinationId":thread,"deliveryId":"forward-1"}}),
        "forward-1",
    )
    .await;
    assert!(
        matches!(&forwarded, Err(AppError::Unavailable(m)) if m.contains("Chief")),
        "{forwarded:?}"
    );
    assert_eq!(deliveries(pool, thread).await?.len(), 1);

    // Authority removed after the message was queued is checked again at delivery: the
    // message is withdrawn, and neither the queue nor the thread is blocked by it.
    sqlx::query("DELETE FROM authz_grants g USING authz_roles r WHERE r.id=g.role_id AND r.org_id=g.org_id AND g.org_id=$1 AND g.subject_id=$2 AND r.name='Contributor'")
        .bind(org).bind(executor).execute(pool).await?;
    // The executor keeps read and edit, as the custom Editor role, but no longer executes.
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
        .bind(Uuid::new_v4()).bind(org).bind(executor).execute(pool).await?;
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(pool)
        .await?;
    let taken = dispatch_one(&state).await;
    assert!(matches!(taken, Ok(true)), "{taken:?}");
    let (_, _, withdrawn) = &deliveries(pool, thread).await?[0];
    assert_eq!(
        withdrawn, "withdrawn",
        "a revoked member's message is not delivered"
    );
    let lifecycle: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert_eq!(
        lifecycle, "running",
        "reconciliation reads where the thread stands"
    );

    // Work that ends while a composer message is on its way leaves that message with
    // Chief, not with a Conflict: the decision is taken under the thread's lock, so it
    // reads the state the message is queued against. Completion holds the work's row
    // until it commits.
    let mut completion = pool.begin().await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *completion)
        .await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(&mut *completion)
        .await?;
    let raced = tokio::spawn(send(owner, json!({"text":"One more tweak."}), "steer-race"));
    while !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
    )
    .bind(holder)
    .fetch_one(pool)
    .await?
    {
        assert!(!raced.is_finished(), "the send must wait for completion");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    completion.commit().await?;
    let raced = raced.await?;
    assert!(
        matches!(&raced, Err(AppError::Unavailable(m)) if m.contains("Chief")),
        "{raced:?}"
    );
    assert_eq!(deliveries(pool, thread).await?.len(), 1);

    // The owner's lapsed client grant is reported as the thread's state, never as the
    // member's own sign-in.
    sqlx::query("UPDATE team_work SET state='ready' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(pool)
        .await?;
    let lapsed = send(owner, json!({"text":"Carry on."}), "steer-3").await;
    assert!(matches!(lapsed, Err(AppError::Conflict(_))), "{lapsed:?}");

    // Chief uses the same queue and lifecycle guards, with conversation-scoped
    // retry identity. It cannot impersonate another client or cross projects.
    sqlx::query("UPDATE agent_connections SET revoked_at=NULL WHERE id=$1")
        .bind(grant)
        .execute(pool)
        .await?;
    let outside_project = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outside this project')")
        .bind(outside_project)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(outside_project)
        .execute(pool)
        .await?;
    let mut chief = crate::intelligence::browser_context(&state, owner, org, Some(project)).await?;
    chief.conversation_id = Some(Uuid::new_v4());
    chief.external_grant_id = Some(grant);
    let scoped = AppState {
        authz: Arc::new(state.authz.within_project(org, project, grant)),
        ..state.clone()
    };
    let people =
        crate::intelligence::guidance::execute(&scoped, &chief, "people.list", json!({})).await?;
    let people = people["items"].as_array().unwrap();
    assert!(people.iter().any(|person| person["id"] == json!(executor)));
    assert!(
        !people
            .iter()
            .any(|person| person["id"] == json!(outside_project))
    );
    let mut unscoped = chief.clone();
    unscoped.project_id = None;
    assert!(matches!(
        crate::intelligence::guidance::execute(&scoped, &unscoped, "people.list", json!({})).await,
        Err(AppError::Forbidden)
    ));
    let adjustment = json!({"threadId":thread,"operationId":"late-answer","message":"Ben answered: use thirty days instead of provisional seven."});
    let receipt = message_native(&state, &chief, &adjustment).await?;
    assert_eq!(receipt["threadId"], json!(thread));
    assert_eq!(receipt["queued"], true);
    assert_eq!(message_native(&state, &chief, &adjustment).await?, receipt);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND origin_grant_id=$2",
    )
    .bind(thread)
    .bind(grant)
    .fetch_one(pool)
    .await?;
    assert_eq!(count, 1, "Chief retries enqueue exactly once");
    let mut changed = adjustment.clone();
    changed["message"] = json!("Different instruction");
    assert!(matches!(
        message_native(&state, &chief, &changed).await,
        Err(AppError::Conflict(_))
    ));
    let mut wrong = chief.clone();
    wrong.project_id = Some(Uuid::new_v4());
    // Cross-project routing hides threads this conversation did not start.
    assert!(matches!(
        message_native(&state, &wrong, &adjustment).await,
        Err(AppError::NotFound)
    ));
    wrong = chief.clone();
    wrong.actor_id = commenter;
    assert!(matches!(
        message_native(&state, &wrong, &adjustment).await,
        Err(AppError::Forbidden)
    ));
    wrong = chief.clone();
    wrong.conversation_id = Some(conversation);
    assert!(matches!(
        message_native(&state, &wrong, &adjustment).await,
        Err(AppError::Forbidden)
    ));
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    // Each refused state says its real reason and names the call that helps.
    for (lifecycle, reason, recovery) in [
        (
            "completed",
            "This thread has finished, so it takes no new messages.",
            "Start new work: create discovery?key=<key> with the request in body.",
        ),
        (
            "stopped",
            "This thread has finished, so it takes no new messages.",
            "Start new work: create discovery?key=<key> with the request in body.",
        ),
        (
            "failed",
            "This thread has failed, so it takes no new messages.",
            "Read threads/<threadId> for the latest delivery, then retry it: create threads/<threadId>/deliveries/<deliveryId>/retries?key=<key>. Or start new work: create discovery?key=<key> with the request in body.",
        ),
        // No delivery here is blocked or spent, so `team.retry` would take none; the
        // project is not archived, so new work can start.
        (
            "blocked",
            "This thread is blocked, so it takes no new messages.",
            "Read threads/<threadId> for its current state. Or start new work: create discovery?key=<key> with the request in body.",
        ),
        (
            "completed",
            "This thread has finished, so it takes no new messages.",
            "Start new work: create discovery?key=<key> with the request in body.",
        ),
    ] {
        sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(lifecycle)
            .execute(pool)
            .await?;
        changed["operationId"] = json!(format!("after-{lifecycle}"));
        match message_native(&state, &chief, &changed).await {
            Err(error @ AppError::ConflictWithRecovery { .. }) => {
                let AppError::ConflictWithRecovery {
                    message,
                    recovery: named,
                } = &error
                else {
                    unreachable!()
                };
                assert_eq!(
                    (message.as_str(), named.as_str()),
                    (reason, recovery),
                    "{lifecycle}"
                );
                assert!(!message.contains("has not finished"));
                let response = axum::response::IntoResponse::into_response(error);
                assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
            }
            other => panic!("{lifecycle}: {other:?}"),
        }
    }
    finished_in_review(&state, pool, &chief, thread, (executor, commenter)).await?;
    // An identical retry remains a receipt even when the original work has ended.
    assert_eq!(message_native(&state, &chief, &adjustment).await?, receipt);
    // Stopping has its own lifecycle route; an unanswered question is not a prerequisite.
    let stop = json!({"threadId":thread,"operationId":"shelve-feature"});
    assert!(matches!(
        stop_native(&state, &chief, &stop).await,
        Err(AppError::Conflict(_))
    ));
    sqlx::query("UPDATE team_work SET state='waiting' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let delivery = ExecutionContext {
        conversation_id: Some(conversation),
        ..chief.clone()
    };
    // Useful judgment can remain open during delivery and after completion.
    sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let judgment = json!({"operationId":"nonblocking-judgment","respondentId":owner,
        "question":"Merge or replace? Proceeding with merge provisionally.","waitForAnswer":false});
    native(&state, &delivery, "team.question", judgment.clone()).await?;
    native(&state, &delivery, "team.question", judgment.clone()).await?;
    let snapshot = status(&state, owner, org, thread).await?;
    assert_eq!(snapshot["state"], "running");
    assert_eq!(snapshot["questions"][0]["waitForAnswer"], false);
    let judgment_id = snapshot["questions"][0]["id"].clone();
    let mut changed_judgment = judgment;
    changed_judgment["waitForAnswer"] = json!(true);
    assert!(matches!(
        native(&state, &delivery, "team.question", changed_judgment).await,
        Err(AppError::Conflict(_))
    ));
    // Ended work refuses a progress report exactly as it refuses a new question, so a
    // session that should not be running cannot change what a person reads.
    let reported = json!({"progress":"The coding session finished. Running its checks."});
    native(&state, &delivery, "team.progress", reported.clone()).await?;
    let progress = || {
        sqlx::query_scalar::<_, String>("SELECT progress FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
    };
    let refused = |lifecycle: &str, result: AppResult<Value>| match result {
        Err(error @ AppError::Conflict(_)) => assert_eq!(
            axum::response::IntoResponse::into_response(error).status(),
            axum::http::StatusCode::CONFLICT,
            "{lifecycle}"
        ),
        other => panic!("{lifecycle}: {other:?}"),
    };
    for lifecycle in ["failed", "completed", "stopped"] {
        sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(lifecycle)
            .execute(pool)
            .await?;
        let working = json!({"progress":"The coding session is working."});
        refused(
            lifecycle,
            native(&state, &delivery, "team.progress", working).await,
        );
        assert_eq!(progress().await?, reported["progress"], "{lifecycle}");
        let question = json!({"operationId":format!("ended-{lifecycle}"),"respondentId":owner,
            "question":"Still there?"});
        let asked = native(&state, &delivery, "team.question", question).await;
        if lifecycle == "completed" {
            // Done reopens when a question is asked (decision "A thread stays the home of its
            // idea"); failed and stopped work cannot ask.
            assert_eq!(asked?["state"], "waiting", "{lifecycle}");
            // The rest of the test reads the thread's earlier questions only.
            sqlx::query(
                "DELETE FROM team_questions WHERE thread_id=$1 AND operation_id='ended-completed'",
            )
            .bind(thread)
            .execute(pool)
            .await?;
        } else {
            refused(lifecycle, asked);
        }
    }
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let owner_grant = agent_access::home_grant(&state, grant).await?;
    let late = json!({"threadId":thread,"questionId":judgment_id,"operationId":"late-judgment","answer":"Replace"});
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM team_deliveries WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    let answered = external(&state, &owner_grant, "team.answer", &late).await?;
    assert_eq!(answered["state"], "completed");
    assert_eq!(answered["questions"][0]["answer"], "Replace");
    external(&state, &owner_grant, "team.answer", &late).await?;
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM team_deliveries WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert_eq!(
        before, after,
        "Late answer and retry do not reopen completed work"
    );
    sqlx::query("UPDATE team_work SET state='waiting' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    for (operation, respondent, question) in [
        ("product-question", owner, "CSV or JSON?"),
        ("integration-question", commenter, "Which filename prefix?"),
    ] {
        let args = json!({"operationId":operation,"respondentId":respondent,"question":question});
        native(&state, &delivery, "team.question", args.clone()).await?;
        native(&state, &delivery, "team.question", args).await?;
    }
    let pending = read_pending_questions(&state, thread).await?;
    let questions = pending["questions"].as_array().unwrap();
    assert_eq!(
        questions.len(),
        2,
        "Independent questions coexist without retry duplicates"
    );
    let first = questions
        .iter()
        .find(|q| q["respondentId"] == json!(owner))
        .unwrap()["id"]
        .clone();
    let second = questions
        .iter()
        .find(|q| q["respondentId"] == json!(commenter))
        .unwrap()["id"]
        .clone();
    let steer = json!({"threadId":thread,"operationId":"question-access-update","message":"The integration respondent can now read this thread. Keep both questions pending until their own answers arrive."});
    message_native(&state, &chief, &steer).await?;
    message_native(&state, &chief, &steer).await?;
    assert_eq!(
        read_pending_questions(&state, thread).await?,
        pending,
        "Authorized steering neither answers nor withdraws pending questions"
    );
    let owner_grant = agent_access::home_grant(&state, grant).await?;
    let answer =
        json!({"threadId":thread,"questionId":first,"operationId":"answer-product","answer":"CSV"});
    external(&state, &owner_grant, "team.answer", &answer).await?;
    external(&state, &owner_grant, "team.answer", &answer).await?;
    assert!(matches!(external(&state, &owner_grant, "team.answer", &json!({"threadId":thread,"questionId":second,"operationId":"wrong-respondent","answer":"cart"})).await, Err(AppError::Forbidden)));
    // A member's answer from Studio takes the same rules: the asked respondent only, a replay
    // queues nothing more, and an id that is no question here is left for the old path.
    let member = |question: &Value, actor: Uuid, op: &str, answer: &str| {
        let payload = json!({"questionId":question,"answer":answer});
        let (state, op) = (state.clone(), op.to_owned());
        async move { member_answer(&state, actor, org, thread, &payload, &op).await }
    };
    assert!(member(&first, owner, "answer-product", "CSV").await?);
    assert!(matches!(
        member(&second, owner, "member-wrong-respondent", "cart").await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        member(&first, owner, "answer-product", "JSON").await,
        Err(AppError::Conflict(_))
    ));
    assert!(!member(&json!(Uuid::new_v4()), owner, "member-unknown", "x").await?);
    let pending = read_pending_questions(&state, thread).await?;
    assert_eq!(pending["questions"].as_array().unwrap().len(), 1);
    assert_eq!(
        pending["questions"][0]["id"], second,
        "One answer leaves the other respondent's question pending"
    );
    let answers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND question_id=$2",
    )
    .bind(thread)
    .bind(first.as_str().unwrap().parse::<Uuid>()?)
    .fetch_one(pool)
    .await?;
    assert_eq!(answers, 1, "Answer retry queues only one continuation");
    let unrelated = ExecutionContext {
        project_id: Some(Uuid::new_v4()),
        ..chief.clone()
    };
    assert!(matches!(
        stop_native(&state, &unrelated, &stop).await,
        Err(AppError::NotFound)
    ));
    for invalid in [
        ExecutionContext {
            actor_id: commenter,
            ..chief.clone()
        },
        ExecutionContext {
            conversation_id: Some(conversation),
            ..chief.clone()
        },
    ] {
        assert!(matches!(
            stop_native(&state, &invalid, &stop).await,
            Err(AppError::Forbidden)
        ));
    }
    let stopped = stop_native(&scoped, &chief, &stop).await?;
    assert_eq!(stopped["state"], "stopped");
    let withdrawn = stopped["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["id"] == second)
        .unwrap();
    assert_eq!(withdrawn["state"], "withdrawn");
    assert!(withdrawn["answer"].is_null());
    assert_eq!(
        read_pending_questions(&state, thread).await?["questions"],
        json!([])
    );
    assert_eq!(
        stop_native(&scoped, &chief, &stop).await?["progress"],
        stopped["progress"]
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_refused_thread_message_names_only_a_call_that_works() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("team_refused_message", 8).await?;
    let result = refusals(&schema.pool(), "test-only".into()).await;
    schema.drop().await?;
    result
}

/// A client's message to work that takes none: the refusal stores nothing and moves
/// nothing, answers the same key alike, and its recovery names a retry only when
/// `team.retry` takes one.
async fn refusals(pool: &PgPool, url: String) -> anyhow::Result<()> {
    let state = contract_state(pool, url).await?;
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(owner).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(owner).bind(conversation).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Delivery','Contract')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,isolated,application_id) VALUES($1,$2,$3,$4,$5,true,'system-agent')")
        .bind(conversation).bind(org).bind(project).bind(owner).bind(format!("team:{thread}")).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant).execute(&mut *tx).await?;
    let opening = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,attempts) VALUES($1,$2,'Use the shared Button.','delivered',1)")
        .bind(opening).bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    let owner_grant = agent_access::home_grant(&state, grant).await?;
    let call = |operation: &'static str, args: Value| {
        let (state, owner_grant) = (state.clone(), owner_grant.clone());
        async move { external(&state, &owner_grant, operation, &args).await }
    };
    let message = |key: &'static str| {
        call(
            "team.message",
            json!({"threadId":thread,"operationId":key,"message":"Make the button blue."}),
        )
    };
    let retry = |delivery: Uuid, key: &'static str| {
        call(
            "team.retry",
            json!({"threadId":thread,"deliveryId":delivery,"operationId":key}),
        )
    };
    let lifecycle = |work: &'static str| async move {
        sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(work)
            .execute(pool)
            .await
    };
    // The work's state, when it last moved, every delivery's state and the retries taken.
    let snapshot = || async {
        let work: (String, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as("SELECT state,updated_at FROM team_work WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        let deliveries: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id,state FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(pool)
        .await?;
        let retries: i64 =
            sqlx::query_scalar("SELECT count(*) FROM team_delivery_retries WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        anyhow::Ok((work, deliveries, retries))
    };
    let refused = |result: AppResult<Value>| match result {
        Err(AppError::ConflictWithRecovery { message, recovery }) => (message, recovery),
        other => panic!("expected a refusal with its recovery: {other:?}"),
    };

    // Running work takes the message; then everything is delivered.
    message("while-running").await?;
    sqlx::query("UPDATE team_deliveries SET state='delivered',attempts=1 WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;

    // Blocked work with no blocked or spent delivery, as a stall sweep or the session
    // ceiling leaves it: the refusal names no retry, because `team.retry` takes none, and
    // names new work instead.
    lifecycle("blocked").await?;
    let before = snapshot().await?;
    let first = refused(message("while-blocked").await);
    assert!(matches!(
        retry(opening, "retry-nothing-blocked").await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(
        first.1,
        "Read threads/<threadId> for its current state. Or start new work: create discovery?key=<key> with the request in body.",
        "{first:?}"
    );
    // The same key is refused alike, and a refusal stores and moves nothing.
    assert_eq!(refused(message("while-blocked").await), first);
    assert_eq!(snapshot().await?, before);

    // With a delivery that spent its budget, or one blocked on its authority or session,
    // the refusal names the retry and that retry is taken.
    const BLOCKED_RETRY: &str = "Read threads/<threadId> for the blocked delivery, then retry it: create threads/<threadId>/deliveries/<deliveryId>/retries?key=<key>.";
    for (delivery, failure, key, retry_key) in [
        ("exhausted", None, "while-exhausted", "retry-exhausted"),
        (
            "blocked",
            Some("authority_or_session"),
            "while-authority-blocked",
            "retry-authority",
        ),
    ] {
        lifecycle("blocked").await?;
        sqlx::query("UPDATE team_deliveries SET state=$2,failure_code=$3 WHERE id=$1")
            .bind(opening)
            .bind(delivery)
            .bind(failure)
            .execute(pool)
            .await?;
        let (_, recovery) = refused(message(key).await);
        assert_eq!(recovery, BLOCKED_RETRY, "{delivery}");
        retry(opening, retry_key).await?;
    }

    // Failed work names a retry of its latest delivery, and that retry is taken.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    lifecycle("failed").await?;
    let (_, recovery) = refused(message("after-failure").await);
    assert_eq!(
        recovery,
        "Read threads/<threadId> for the latest delivery, then retry it: create threads/<threadId>/deliveries/<deliveryId>/retries?key=<key>. Or start new work: create discovery?key=<key> with the request in body."
    );
    let latest: Uuid = sqlx::query_scalar(
        "SELECT id FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    retry(latest, "retry-failed").await?;

    // After the work ended, a replay of the accepted key changes nothing.
    lifecycle("completed").await?;
    let before = snapshot().await?;
    message("while-running").await?;
    assert_eq!(snapshot().await?, before);

    // A blocked thread in an archived project, where new work cannot start, never reaches
    // that refusal: an archived project allows only reads. The owner's connection lives in
    // another project and still covers this one.
    let home = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Home','home')")
        .bind(home)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(home).bind(org).bind(owner).execute(pool).await?;
    sqlx::query("UPDATE agent_connections SET project_id=$2 WHERE id=$1")
        .bind(grant)
        .bind(home)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(grant)
    .bind(org)
    .bind(project)
    .execute(pool)
    .await?;
    sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    lifecycle("blocked").await?;
    let covering = agent_access::active_grant(&state, grant, project).await?;
    let archived = external(
        &state,
        &covering,
        "team.message",
        &json!({"threadId":thread,"operationId":"while-archived","message":"Make the button blue."}),
    )
    .await;
    assert!(matches!(archived, Err(AppError::Forbidden)), "{archived:?}");
    Ok(())
}

/// An Our Git repository of `project` with its connection, once. No Git is behind it.
pub(super) async fn our_git_repository(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'fixture','our-git','token',$1::text,'organization',$2,'Our Git',$1::text,$1::text,'active') ON CONFLICT(id) DO NOTHING")
        .bind(repository).bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'org/'||$1::text,'main',true) ON CONFLICT(id) DO NOTHING")
        .bind(repository).bind(project).execute(pool).await?;
    Ok(())
}

/// Two GitHub repositories of `project`: `9` is acme/shop and `10` is acme/docs.
pub(super) async fn github_repositories(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,91,'acme','Organization')")
        .bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,91,9,'acme/shop','main'),($1,$2,91,10,'acme/docs','main')")
        .bind(project).bind(org).execute(pool).await?;
    Ok(())
}

/// A delivery result of `thread`, as its completion records one, for work in both repositories.
pub(super) async fn delivered_pull_request(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    creator: Uuid,
    pull_request: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data,created_at) VALUES($1,$2,$3,$4,'document',$5,$6,clock_timestamp())")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(thread).bind(creator)
        .bind(json!({"deliveryOperationId": Uuid::new_v4(), "delivered": {"repositories": [
            {"name": "docs", "branch": "system/fix", "commit": "abcdef1", "pullRequest": null},
            {"name": "shop", "branch": "system/fix", "commit": "abcdef1", "pullRequest": pull_request}]}}))
        .execute(pool).await?;
    Ok(())
}

/// Finished work takes a message from a member who may steer it while its own change is in
/// review. Once that change is approved, merged or rejected, or the thread is closed, the
/// message is refused. Help and a composer message never start it.
async fn finished_in_review(
    state: &AppState,
    pool: &PgPool,
    chief: &ExecutionContext,
    thread: Uuid,
    (executor, commenter): (Uuid, Uuid),
) -> anyhow::Result<()> {
    let (org, project) = (chief.organization_id, chief.project_id.unwrap());
    let repository = Uuid::new_v4();
    let submit = |repository: Uuid, change: &'static str, branch: Option<&'static str>| async move {
        our_git_repository(pool, org, project, repository).await?;
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,created_at) VALUES($1,$2,$3,$4,'b','a','c',$5,$6,$7,clock_timestamp())")
            .bind(Uuid::new_v4()).bind(project).bind(thread).bind(repository).bind(change).bind(executor).bind(branch)
            .execute(pool).await
    };
    let finish = || async move {
        sqlx::query(
            "UPDATE team_work SET state='completed',progress='Delivered' WHERE thread_id=$1",
        )
        .bind(thread)
        .execute(pool)
        .await
    };
    let work = || {
        sqlx::query_scalar::<_, String>("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
    };
    let send = |operation: String| async move {
        message_native(
            state,
            chief,
            &json!({"threadId":thread,"operationId":operation,"message":"Also fix the empty state."}),
        )
        .await
    };
    let refused = |answer: AppResult<Value>, case: &str| {
        assert!(
            matches!(&answer, Err(AppError::ConflictWithRecovery { message, .. })
                if message == "This thread has finished, so it takes no new messages."),
            "{case}: {answer:?}"
        );
    };

    // A change raised from a member's own branch is not one this thread can correct.
    finish().await?;
    submit(repository, "pending", Some("ana/fix")).await?;
    refused(send("review-raised".into()).await, "a member's branch");

    for change in ["pending", "held"] {
        finish().await?;
        submit(repository, change, None).await?;
        // Neither a teammate's help nor someone who may only comment starts it again.
        assert!(!steer_with_help(state, thread, commenter, Uuid::new_v4(), "A fact").await?);
        let mut reader = chief.clone();
        reader.actor_id = commenter;
        reader.external_grant_id = None;
        let denied = message_native(
            state,
            &reader,
            &json!({"threadId":thread,"operationId":"review-reader","message":"Stop."}),
        )
        .await;
        assert!(matches!(denied, Err(AppError::Forbidden)), "{denied:?}");
        // The composer's words stay with Chief, who reads what the member wants.
        assert!(
            !takes_composer_message(state, executor, org, thread, "Hi", false, "review-composer")
                .await?
        );
        assert_eq!(work().await?, "completed", "{change}");

        // Two messages at once: one starts the work, and the other waits behind it.
        let (first, second) = tokio::join!(
            send(format!("review-{change}-1")),
            send(format!("review-{change}-2"))
        );
        assert_eq!(
            (first?["queued"].clone(), second?["queued"].clone()),
            (json!(true), json!(true))
        );
        // The same message again is a receipt.
        send(format!("review-{change}-1")).await?;
        let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='queued' AND operation_id LIKE '%:review-' || $2 || '-%'")
            .bind(thread).bind(change).fetch_one(pool).await?;
        assert_eq!((work().await?.as_str(), queued), ("queued", 2), "{change}");
        let progress: String =
            sqlx::query_scalar("SELECT progress FROM team_work WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        assert_ne!(
            progress, "Delivered",
            "the thread no longer reads as delivered"
        );
    }
    // The newest submission of the thread's branch decides.
    for change in ["approved", "merged", "rejected"] {
        finish().await?;
        submit(repository, change, None).await?;
        refused(send(format!("review-{change}")).await, change);
        assert_eq!(work().await?, "completed", "{change}");
    }
    // One repository's change is merging while another's waits: nothing is started.
    submit(repository, "approved", None).await?;
    submit(Uuid::new_v4(), "pending", None).await?;
    refused(send("review-merging".into()).await, "one change is merging");
    submit(repository, "merged", None).await?;
    // A closed thread sends new work to a new thread, whatever its change is.
    sqlx::query("INSERT INTO thread_closures(thread_id,state,reason,set_by) VALUES($1,'closed','finished',$2)")
        .bind(thread).bind(executor).execute(pool).await?;
    refused(send("review-closed".into()).await, "a closed thread");
    sqlx::query("DELETE FROM thread_closures WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM source_submissions WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;

    // A pull request on GitHub is in review until it is merged or closed. A teammate's pull
    // requests on the same thread are not the delivery's, even one with the same number.
    github_repositories(pool, org, project).await?;
    let link = |repository: &'static str, number: &'static str| {
        sqlx::query("INSERT INTO thread_external_changes(project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,'github',$3,$4,$5,$6)")
            .bind(project).bind(thread).bind(repository).bind(number).bind(executor).bind(Uuid::new_v4())
    };
    link("9", "8").execute(pool).await?;
    link("10", "7").execute(pool).await?;
    refused(send("review-theirs".into()).await, "no delivery result");
    delivered_pull_request(pool, org, project, thread, executor, None).await?;
    refused(
        send("review-theirs".into()).await,
        "a result with no pull request",
    );
    let own = Some("https://github.com/acme/shop/pull/7");
    delivered_pull_request(pool, org, project, thread, executor, own).await?;
    refused(
        send("review-theirs".into()).await,
        "only a teammate's pull requests are open",
    );
    link("9", "7").execute(pool).await?;
    send("review-pull".into()).await?;
    assert_eq!(work().await?, "queued");
    for ended in ["merged_at=now()", "merged_at=NULL,closed_at=now()"] {
        finish().await?;
        sqlx::query(&format!(
            "UPDATE thread_external_changes SET {ended} WHERE thread_id=$1 AND external_repository_id='9' AND external_change_id='7'"
        ))
        .bind(thread)
        .execute(pool)
        .await?;
        refused(send("review-pull-ended".into()).await, ended);
    }
    // A pull request someone linked does not reopen work whose own change is settled.
    sqlx::query(
        "UPDATE thread_external_changes SET merged_at=NULL,closed_at=NULL WHERE thread_id=$1",
    )
    .bind(thread)
    .execute(pool)
    .await?;
    submit(repository, "merged", None).await?;
    refused(
        send("review-linked".into()).await,
        "its own change is merged",
    );
    sqlx::query("DELETE FROM source_submissions WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;

    // What this check made is not the caller's.
    sqlx::query("DELETE FROM resources WHERE parent_id=$1 AND data ? 'deliveryOperationId'")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM thread_external_changes WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query(
        "DELETE FROM team_deliveries WHERE thread_id=$1 AND operation_id LIKE '%:review-%'",
    )
    .bind(thread)
    .execute(pool)
    .await?;
    finish().await?;
    Ok(())
}
