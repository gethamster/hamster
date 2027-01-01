use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_completion_publishes_once_and_preserves_thread_visibility() -> anyhow::Result<()>
{
    let identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("delivery_result", 8).await?;
    let pool = scratch.pool();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "delivery-result-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some("isolated-result-test-service-secret-long-enough".into()),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let outcome = exercise(&state, identity.issuer()).await;
    scratch.drop().await?;
    outcome
}

struct Fixture {
    context: ExecutionContext,
    binding: Uuid,
    thread: Uuid,
    org: Uuid,
    project: Uuid,
    reader: Uuid,
}

async fn fixture(state: &AppState, issuer: &str) -> anyhow::Result<Fixture> {
    // The fixture supplies a live generation; the separate minion contract
    // exercises bearer and assertion verification before this owning operation.
    // SAFETY: this ignored integration test runs alone with process-wide fixture settings.
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "isolated-result-test-service-secret-long-enough",
        );
    }
    let actor = Uuid::new_v4();
    let reader = Uuid::new_v4();
    let (project, thread, conversation, grant, binding, principal) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = state.pool.begin().await?;
    for user in [actor, reader] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Result test')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(reader)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Result','result')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3),($4,$2,$1,$1,'thread',$3),($5,$2,$1,$2,'conversation',$3)")
        .bind(project).bind(org).bind(actor).bind(thread).bind(conversation).execute(&mut *tx).await?;
    state
        .authz
        .grant_participant_role_in_tx(&mut tx, org, project, actor, reader)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Result','Result')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Result',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,'result-test')")
        .bind(conversation).bind(org).bind(project).bind(actor).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_principals(id,org_id,project_id,resource_id,kind,issuer,subject,state) VALUES($1,$2,$3,$4,'delivery',$5,'delivery','active')")
        .bind(principal).bind(org).bind(project).bind(thread).bind(issuer).execute(&mut *tx).await?;
    let scope = json!({"revision":Uuid::new_v4(),"scope":{"fileId":Uuid::new_v4()}});
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,agent_principal_id,scope_binding) VALUES($1,$2,$3,$4,$5,$6,'result','fixture',$7,$8)")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).bind(principal).bind(scope).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'sandbox','result-test')")
        .bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'sandbox','result-test','http://127.0.0.1:1/')")
        .bind(binding).bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut context = crate::intelligence::browser_context(state, actor, org, Some(thread)).await?;
    context.conversation_id = Some(conversation);
    context.project_id = Some(project);
    context.external_grant_id = Some(grant);
    Ok(Fixture {
        context,
        binding,
        thread,
        org,
        project,
        reader,
    })
}

async fn exercise(state: &AppState, issuer: &str) -> anyhow::Result<()> {
    let Fixture {
        context,
        binding,
        thread,
        org,
        project,
        reader,
    } = fixture(state, issuer).await?;
    refuses_unrecorded_or_failed_validation(state, &context, binding).await?;
    let commit = "a".repeat(40);
    record(
        state,
        &context,
        binding,
        "arithmetic-check",
        json!(0),
        Value::Null,
        &commit,
    )
    .await?;
    let binding = recover(state, thread, binding).await?;
    let stale = json!({"operationId":"complete-result","summary":"137 * 29 = 3973","validationRuns":["arithmetic-check"],"_minionBinding":binding});
    match super::super::native(state, &context, "team.complete", stale).await {
        Err(AppError::Conflict(message)) => {
            assert!(
                message.contains("Rerun validation in the recovered delivery sandbox"),
                "{message}"
            )
        }
        other => panic!("pre-recovery validation completed recovered work: {other:?}"),
    }
    record(
        state,
        &context,
        binding,
        "arithmetic-check-recovered",
        json!(0),
        Value::Null,
        &commit,
    )
    .await?;
    let args = json!({"operationId":"complete-result","title":"Compute 137 times 29","summary":"137 * 29 = 3973","validationRuns":["arithmetic-check","arithmetic-check-recovered"],
        "newTerms":[{"name":"Stale task","meaning":"An open task untouched for 90 days."}],
        "moreComing":"The new database test was not run here. Run it locally.","_minionBinding":binding});
    // A queued steer message or failed work must never be overwritten as completed.
    let queued = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'steer')")
        .bind(queued)
        .bind(thread)
        .execute(&state.pool)
        .await?;
    assert!(matches!(
        super::super::native(state, &context, "team.complete", args.clone()).await,
        Err(AppError::Conflict(message)) if message.contains("messages")
    ));
    let lifecycle: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(lifecycle, "queued");
    sqlx::query("DELETE FROM team_deliveries WHERE id=$1")
        .bind(queued)
        .execute(&state.pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='failed' WHERE thread_id=$1")
        .bind(thread)
        .execute(&state.pool)
        .await?;
    assert!(matches!(
        super::super::native(state, &context, "team.complete", args.clone()).await,
        Err(AppError::Conflict(message)) if message == "Failed work cannot be completed."
    ));
    sqlx::query("UPDATE team_work SET state='queued' WHERE thread_id=$1")
        .bind(thread)
        .execute(&state.pool)
        .await?;
    // The agent declared a preview in this generation.
    sqlx::query("UPDATE team_delivery_bindings SET preview_ports='{3000}' WHERE id=$1")
        .bind(binding)
        .execute(&state.pool)
        .await?;
    let first = super::super::native(state, &context, "team.complete", args.clone()).await?;
    // Work the delivery could not check keeps the thread out of Done (studio-agent-api L17).
    let closeout: (String, Option<String>) =
        sqlx::query_as("SELECT kind,reason FROM thread_closeouts WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(
        closeout,
        (
            "more_coming".into(),
            Some("The new database test was not run here. Run it locally.".into())
        )
    );
    // Completing is not opening the preview: the suspension right after it is not
    // deferred, so the thread never reads as held for a preview nobody opened.
    let (live, _) = super::super::minion::active(state, binding).await?;
    let mut held = state.pool.begin().await?;
    super::super::minion::request_suspension(
        &mut held,
        &live,
        &json!({"operationId":"after-completion","generation":2,"draftCheckpoint":"a".repeat(64)}),
    )
    .await?;
    let phase: String =
        sqlx::query_scalar("SELECT phase FROM team_delivery_environments WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&mut *held)
            .await?;
    assert_eq!(
        phase, "suspend_requested",
        "a suspension after completion is not deferred"
    );
    held.rollback().await?;
    // The delivered link still opens: retention runs from completion.
    let retained: bool = sqlx::query_scalar(&format!(
        "SELECT {} FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE e.thread_id=$1",
        super::super::preview::RETAINED
    ))
    .bind(thread)
    .fetch_one(&state.pool)
    .await?;
    assert!(
        retained,
        "a delivered thread is retained from its completion"
    );
    let reconciled: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT reconciled_at FROM team_delivery_recoveries WHERE thread_id=$1 AND generation=2",
    )
    .bind(thread)
    .fetch_one(&state.pool)
    .await?;
    assert!(reconciled.is_some(), "completion reconciles the recovery");
    assert_eq!(first["state"], "completed");
    assert_eq!(first["results"].as_array().unwrap().len(), 1);
    let receipt = &first["results"][0];
    assert_eq!(receipt["deliveryPrincipal"]["issuer"], issuer);
    let evidence = &receipt["validationRuns"][0];
    assert_eq!(evidence["operationId"], "arithmetic-check");
    assert_eq!(evidence["exitCode"], 0);
    assert_eq!(
        evidence["revisions"]["/sandbox/app"]["commit"],
        json!(commit)
    );
    assert_eq!(evidence["environment"]["toolchain"], "/usr/bin/python3");
    // Names delivery invented become vocabulary evidence, in the completing transaction.
    assert_eq!(receipt["newTerms"][0]["name"], "Stale task");
    let learned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM vocabulary_evidence WHERE project_id=$1 AND source='delivery'",
    )
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(learned, 1);
    let replay = super::super::native(state, &context, "team.complete", args.clone()).await?;
    assert_eq!(first["results"], replay["results"]);
    let file: Uuid = serde_json::from_value(receipt["fileId"].clone())?;
    let outcomes: Vec<(String, Value)> = sqlx::query_as(
        "SELECT operation_id,data FROM thread_activity WHERE thread_id=$1 AND kind='outcome' AND data->>'state'='completed'",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    assert_eq!(
        outcomes.len(),
        1,
        "replaying team.complete must not emit duplicate outcome rows: {outcomes:?}"
    );
    assert_eq!(outcomes[0].0, format!("outcome:{thread}:completed:{file}"));
    assert_eq!(outcomes[0].1["reason"], "Compute 137 times 29");
    let mut mirrored = json!({
        "change": "outcome",
        "by": null,
        "data": outcomes[0].1,
    });
    crate::system_mcp::events::thread_list_feed::describe_mirror(
        crate::thread_conversation::EVENT,
        "outcome",
        &mut mirrored,
    );
    assert_eq!(mirrored["line"], "Delivery finished: Compute 137 times 29");
    let mut changed = args.clone();
    changed["summary"] = json!("different");
    assert!(matches!(
        super::super::native(state, &context, "team.complete", changed).await,
        Err(AppError::Conflict(_))
    ));
    assert!(state.authz.check(reader, org, file, "read").await.is_ok());
    sqlx::query("UPDATE resources SET private=true WHERE id=$1")
        .bind(thread)
        .execute(&state.pool)
        .await?;
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&state.pool)
        .await?;
    assert!(state.authz.check(reader, org, file, "read").await.is_err());
    let publications: i64 =
        sqlx::query_scalar("SELECT count(*) FROM knowledge_file_publications WHERE project_id=$1")
            .bind(project)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(publications, 1);
    sqlx::query("UPDATE team_delivery_bindings SET state='revoked' WHERE id=$1")
        .bind(binding)
        .execute(&state.pool)
        .await?;
    assert!(
        super::super::native(state, &context, "team.complete", args)
            .await
            .is_err()
    );
    Ok(())
}

/// A replacement as the lifecycle owner records it: generation 2 in a new sandbox,
/// generation 1's binding revoked, its validation runs kept.
async fn recover(state: &AppState, thread: Uuid, lost: Uuid) -> anyhow::Result<Uuid> {
    let binding = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE team_delivery_bindings SET state='revoked',revoked_at=now(),revoke_reason='provider_lost' WHERE id=$1")
        .bind(lost).execute(&mut *tx).await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='active',generation=2,sandbox_id='sandbox-2' WHERE thread_id=$1")
        .bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,2,'sandbox-2','result-test','http://127.0.0.1:1/')")
        .bind(binding).bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,lost_sandbox_id,sandbox_id,restarted,lost_at,capture_window_seconds,capture_bound_seconds,within_bound) VALUES($1,2,1,'sandbox','sandbox-2',false,now(),0,120,true)")
        .bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(binding)
}

/// Records a run through the same operation the thread environment's runtime uses.
async fn record(
    state: &AppState,
    context: &ExecutionContext,
    binding: Uuid,
    id: &str,
    exit: Value,
    missing: Value,
    commit: &str,
) -> AppResult<Value> {
    let generation: i64 =
        sqlx::query_scalar("SELECT generation FROM team_delivery_bindings WHERE id=$1")
            .bind(binding)
            .fetch_one(&state.pool)
            .await?;
    let args = json!({"operationId":id,"generation":generation,"command":["python3","-m","pytest","-q"],
        "exitCode":exit,"missingToolchain":missing,
        "revisions":{"/sandbox/app":{"commit":commit,"dirty":false}},
        "environment":{"toolchain":"/usr/bin/python3","toolchainVersion":"Python 3.12.3","os":"Ubuntu 24.04"},
        "outputTail":"12 passed","startedAt":1_800_000_000,"finishedAt":1_800_000_009,"_minionBinding":binding});
    super::super::native(state, context, "team.validation", args).await
}

/// The reported failure: Delivery said pytest passed in a sandbox without Python.
async fn refuses_unrecorded_or_failed_validation(
    state: &AppState,
    context: &ExecutionContext,
    binding: Uuid,
) -> anyhow::Result<()> {
    let complete = |runs: Value| json!({"operationId":"complete-unverified","summary":"Added the parser.","validationRuns":runs,"_minionBinding":binding});
    let claim = json!({"operationId":"complete-unverified","summary":"Added the parser.","validation":"pytest: 12 passed","_minionBinding":binding});
    assert!(matches!(
        super::super::native(state, context, "team.complete", claim).await,
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        super::super::native(
            state,
            context,
            "team.complete",
            complete(json!(["never-ran"]))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let commit = "b".repeat(40);
    record(
        state,
        context,
        binding,
        "no-python",
        Value::Null,
        json!("python3"),
        &commit,
    )
    .await?;
    match super::super::native(
        state,
        context,
        "team.complete",
        complete(json!(["no-python"])),
    )
    .await
    {
        Err(AppError::Conflict(message)) => {
            assert!(message.contains("`python3` is not installed"), "{message}")
        }
        other => panic!("missing toolchain completed: {other:?}"),
    }
    // A run that passed on uncommitted changes validates no delivered code.
    let generation: i64 =
        sqlx::query_scalar("SELECT generation FROM team_delivery_bindings WHERE id=$1")
            .bind(binding)
            .fetch_one(&state.pool)
            .await?;
    let dirty = json!({"operationId":"pytest-dirty","generation":generation,"command":["python3","-m","pytest","-q"],
        "exitCode":0,"missingToolchain":null,
        "revisions":{"/sandbox/app":{"commit":commit,"dirty":true}},
        "environment":{"toolchain":"/usr/bin/python3","toolchainVersion":"Python 3.12.3","os":"Ubuntu 24.04"},
        "outputTail":"12 passed","startedAt":1_800_000_000,"finishedAt":1_800_000_009,"_minionBinding":binding});
    super::super::native(state, context, "team.validation", dirty).await?;
    match super::super::native(
        state,
        context,
        "team.complete",
        complete(json!(["pytest-dirty"])),
    )
    .await
    {
        Err(AppError::Conflict(message)) => {
            assert!(
                message.contains("uncommitted changes in /sandbox/app"),
                "{message}"
            )
        }
        other => panic!("run on uncommitted changes completed: {other:?}"),
    }
    record(
        state,
        context,
        binding,
        "pytest-failed",
        json!(1),
        Value::Null,
        &commit,
    )
    .await?;
    assert!(matches!(
        super::super::native(
            state,
            context,
            "team.complete",
            complete(json!(["pytest-failed"]))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    // A replayed record is accepted; the same ID cannot name a different outcome.
    record(
        state,
        context,
        binding,
        "pytest-failed",
        json!(1),
        Value::Null,
        &commit,
    )
    .await?;
    assert!(matches!(
        record(
            state,
            context,
            binding,
            "pytest-failed",
            json!(0),
            Value::Null,
            &commit
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let status = super::super::native(
        state,
        context,
        "team.get",
        json!({"_minionBinding":binding}),
    )
    .await?;
    assert_ne!(status["state"], "completed");
    assert_eq!(status["validationRuns"].as_array().map(Vec::len), Some(3));
    Ok(())
}

#[test]
fn the_pull_request_is_the_summary_link_to_a_project_repository() {
    let repositories = ["acme/shop".to_owned()];
    let summary = "Opened https://github.com/evil/shop/pull/9 by mistake, then https://github.com/Acme/Shop/pull/42.";
    assert_eq!(
        pull_request(summary, &repositories).as_deref(),
        Some("https://github.com/acme/shop/pull/42"),
        "the project's own repository, as Studio names it"
    );
    for other in [
        "https://github.com/evil/shop/pull/9",
        "https://github.com/acme/shop/pull/12345678901",
        "https://github.com/acme/shop/issues/42",
        "http://github.com/acme/shop/pull/42",
        "https://github.com.evil/acme/shop/pull/42",
        "",
    ] {
        assert_eq!(pull_request(other, &repositories), None, "{other}");
    }
}

/// With tenant role sync on, `team.complete` never re-reads the owner's tenant role inside
/// its transaction, which holds the organization row a role sync takes. The provider answers
/// the owner with no grant while their own grants keep their access, so no role read ever
/// marks them fresh: a re-read inside the transaction would wait on its own row.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_completion_never_rechecks_the_owner_role_in_its_transaction() -> anyhow::Result<()>
{
    let identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("delivery_result_role", 8).await?;
    let pool = scratch.pool();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "delivery-result-role-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some("isolated-result-test-service-secret-long-enough".into()),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let outcome = completes_with_role_sync(&state, identity.issuer()).await;
    scratch.drop().await?;
    outcome
}

async fn completes_with_role_sync(state: &AppState, issuer: &str) -> anyhow::Result<()> {
    use super::super::owner_lapse_tests::{
        BLOCKED_SESSIONS, OWNER_SUBJECT, OwnerRole, serve_roles,
    };
    let Fixture {
        context,
        binding,
        org,
        ..
    } = fixture(state, issuer).await?;
    record(
        state,
        &context,
        binding,
        "role-check",
        json!(0),
        Value::Null,
        &"a".repeat(40),
    )
    .await?;
    let _provider = serve_roles(
        &state.pool,
        org,
        &[(context.actor_id, OWNER_SUBJECT)],
        OwnerRole::Absent,
    )
    .await?;
    let mut request = tokio::spawn({
        let (state, context) = (state.clone(), context.clone());
        let args = json!({"operationId":"complete-role-sync","summary":"137 * 29 = 3973","validationRuns":["role-check"],"_minionBinding":binding});
        async move { super::super::native(&state, &context, "team.complete", args).await }
    });
    match tokio::time::timeout(std::time::Duration::from_secs(10), &mut request).await {
        Ok(completed) => {
            completed??;
            Ok(())
        }
        Err(_) => {
            let sessions: Vec<(i32, String, String, String, String, Vec<i32>)> =
                sqlx::query_as(BLOCKED_SESSIONS)
                    .fetch_all(&state.pool)
                    .await?;
            // Release the completion's transaction and the role sync that waits on it, so
            // the schema can be dropped.
            sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() AND (state='idle in transaction' OR wait_event_type='Lock')")
                .execute(&state.pool)
                .await?;
            request.abort();
            anyhow::bail!("team.complete waited on its own organization row: {sessions:?}")
        }
    }
}

#[test]
fn delivered_reads_the_optional_title_and_repositories() {
    // An agent that sends neither completes as before.
    assert_eq!(
        delivered(&json!({})).unwrap(),
        json!({"title": null, "details": null, "repositories": []})
    );
    let args = json!({"title": " Open todo counter ", "details": "Shows N left.", "repositories": [
        {"name": "todo-app", "branch": "threads/a", "commit": "cfdc469ce747", "pullRequest": "https://github.com/o/todo-app/pull/10"},
        {"name": "api", "branch": "threads/a", "commit": "0123456"},
    ]});
    assert_eq!(
        delivered(&args).unwrap(),
        json!({"title": "Open todo counter", "details": "Shows N left.", "repositories": [
            {"name": "todo-app", "branch": "threads/a", "commit": "cfdc469ce747", "pullRequest": "https://github.com/o/todo-app/pull/10"},
            {"name": "api", "branch": "threads/a", "commit": "0123456", "pullRequest": null},
        ]})
    );
    for bad in [
        json!({"title": "two\nlines"}),
        json!({"title": "x".repeat(121)}),
        json!({"details": "x".repeat(4001)}),
        json!({"repositories": [{"name": "a", "branch": "b", "commit": "not-hex"}]}),
        json!({"repositories": [{"name": "a", "branch": "b", "commit": "0123456", "pullRequest": "http://x"}]}),
        json!({"repositories": [{"branch": "b", "commit": "0123456"}]}),
    ] {
        assert!(delivered(&bad).is_err(), "{bad}");
    }
}

/// A delivery sandbox's change takes the session's details first, else its summary, cut at a
/// line end with an ellipsis, which leaves room to say that the change was updated again.
#[test]
fn a_delivery_describes_its_change_with_room_for_an_update() {
    assert_eq!(change_description(None, None), None);
    assert_eq!(
        change_description(Some("  "), Some(" Summary ")).as_deref(),
        Some("Summary")
    );
    assert_eq!(
        change_description(Some("Details"), Some("Summary")).as_deref(),
        Some("Details")
    );
    let long = format!("{}\n{}", "a".repeat(700), "b".repeat(700));
    let cut = change_description(None, Some(&long)).unwrap();
    assert_eq!(cut, format!("{}…", "a".repeat(700)));
    let one_line = "c".repeat(1500);
    let cut = change_description(Some(&one_line), None).unwrap();
    assert!(cut.ends_with('…'));
    assert_ne!(moved_description(&cut), cut);
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_delivery_sandbox_comments_on_its_own_thread() -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("sandbox_comment", 8).await?;
    let pool = scratch.pool();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "sandbox-comment-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some("isolated-result-test-service-secret-long-enough".into()),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let outcome = comments(&state, identity.issuer()).await;
    scratch.drop().await?;
    outcome
}

async fn comments(state: &AppState, issuer: &str) -> anyhow::Result<()> {
    let Fixture {
        context,
        binding,
        thread,
        org,
        project,
        reader,
    } = fixture(state, issuer).await?;
    let since = chrono::Utc::now() - chrono::Duration::seconds(5);
    // The member follows the thread they started.
    let mut conn = state.pool.acquire().await?;
    crate::thread_conversation::subscribe(
        &mut conn,
        org,
        thread,
        &[context.actor_id],
        crate::thread_conversation::Reason::Started,
    )
    .await?;
    drop(conn);
    let body =
        "Tabs now keep their place when you switch back. Next I'm checking the release page.";
    let args = json!({"operationId":"outbox-1","body":body,"_minionBinding":binding});
    let first = super::super::native(state, &context, "team.comment", args.clone()).await?;
    let again = super::super::native(state, &context, "team.comment", args).await?;
    assert_eq!(
        first["entryId"], again["entryId"],
        "a retry is the same comment"
    );
    let entry: (Uuid, String, Value, Option<String>) = sqlx::query_as(
        "SELECT actor_id,kind,data,body FROM thread_activity WHERE thread_id=$1 AND operation_id LIKE 'sandbox-comment:%'",
    )
    .bind(thread)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(
        entry.0, context.actor_id,
        "written as the member it works for"
    );
    assert_eq!(entry.1, "comment");
    assert_eq!(entry.2["agent"], "delivery-sandbox");
    assert_eq!(entry.3.as_deref(), Some(body));
    // The member hears what their sandbox wrote, though it carries their name.
    let heard = crate::thread_conversation::changed(
        &state.pool,
        org,
        context.actor_id,
        &[project],
        Some(thread),
        since,
        10,
        None,
    )
    .await?;
    let id: Uuid = serde_json::from_value(first["entryId"].clone())?;
    assert!(heard.iter().any(|(_, entry, _)| *entry == id), "{heard:?}");
    let shown = crate::thread_conversation::summary(
        &json!({"kind":"comment","by":{"name":"Result test"},"data":{"agent":"delivery-sandbox"}}),
    );
    assert_eq!(
        shown,
        "Result test's delivery sandbox commented on the thread"
    );
    // A Settings page the sandbox names is a link on the thread.
    let page = json!({"operationId":"outbox-page","body":"Choose a model in Settings → Instance → Inference → Models.","_minionBinding":binding});
    let page = super::super::native(state, &context, "team.comment", page).await?;
    let shown: String = sqlx::query_scalar("SELECT body FROM thread_activity WHERE id=$1")
        .bind(Uuid::parse_str(page["entryId"].as_str().unwrap())?)
        .fetch_one(&state.pool)
        .await?;
    assert!(
        shown.contains("/#settings/instance-inference?tab=models)"),
        "{shown}"
    );
    // Too long, or after the thread closed: refused, nothing written.
    let long = json!({"operationId":"outbox-2","body":"x".repeat(601),"_minionBinding":binding});
    assert!(matches!(
        super::super::native(state, &context, "team.comment", long).await,
        Err(AppError::Invalid(_))
    ));
    // A comment for the requester is addressed to whoever asked for the latest work.
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,state,sequence) VALUES($1,$2,'Also the release page',$3,'delivered',1)")
        .bind(Uuid::new_v4())
        .bind(thread)
        .bind(reader)
        .execute(&state.pool)
        .await?;
    let told = json!({"operationId":"outbox-3","body":"A design choice is up as a proposal on this thread.","notify":"requester","_minionBinding":binding});
    let told = super::super::native(state, &context, "team.comment", told).await?;
    let addressed: Vec<Uuid> =
        sqlx::query_scalar("SELECT addressed FROM thread_activity WHERE id=$1")
            .bind(Uuid::parse_str(told["entryId"].as_str().unwrap())?)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(addressed, vec![reader]);
    assert!(entry.2.get("milestone").is_none());
    let milestone = json!({"operationId":"outbox-milestone","body":"Two steps are working.","milestone":true,"_minionBinding":binding});
    let posted = super::super::native(state, &context, "team.comment", milestone).await?;
    let data: Value =
        sqlx::query_scalar("SELECT data FROM thread_activity WHERE id=$1 AND thread_id=$2")
            .bind(Uuid::parse_str(posted["entryId"].as_str().unwrap())?)
            .bind(thread)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(data["milestone"], true);
    // Without a live binding, a sandbox writes nothing.
    sqlx::query("UPDATE team_delivery_bindings SET state='revoked' WHERE id=$1")
        .bind(binding)
        .execute(&state.pool)
        .await?;
    let revoked = json!({"operationId":"outbox-4","body":"Still here.","_minionBinding":binding});
    assert!(
        super::super::native(state, &context, "team.comment", revoked)
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn an_update_never_cuts_what_the_change_already_says() {
    let max = crate::source::raise::DESCRIPTION_MAX;
    assert_eq!(
        updated_description("Adds a greeting.", " It says welcome. "),
        "Adds a greeting.\n\nUpdate: It says welcome."
    );
    // The same words again add nothing.
    let once = updated_description("Adds a greeting.", "It says welcome.");
    assert_eq!(updated_description(&once, "It says welcome."), once);
    // An update that is cut, left out or has no words leaves one fixed line, and only once.
    let more = "\n\nUpdated again. The thread says what changed.";
    assert_eq!(updated_description(&once, " "), format!("{once}{more}"));
    let first = "é".repeat(max - 200);
    let long = updated_description(&first, &"x".repeat(max));
    assert_eq!(long.chars().count(), max);
    assert!(long.starts_with(&first) && long.ends_with(&format!("x…{more}")));
    let nearly = "é".repeat(max - 60);
    let left_out = updated_description(&nearly, &"It says welcome.".repeat(4));
    assert_eq!(left_out, format!("{nearly}{more}"));
    for (text, update) in [(&long, "x".repeat(max)), (&left_out, "Another.".repeat(9))] {
        assert_eq!(updated_description(text, &update), *text);
        assert_eq!(moved_description(text), *text);
    }
    // Cut at a line end, an update leaves room that the same update does not use again.
    let lines = format!("{}\n{}", "a".repeat(200), "b".repeat(200));
    let at_line = updated_description(&"é".repeat(600), &lines);
    assert!(at_line.ends_with(&format!("a…{more}")));
    assert_eq!(updated_description(&at_line, &lines), at_line);
    // Several corrections: the room for the line stays free, so the one left out is not hidden.
    let first = "é".repeat(450);
    let text = ["a", "b", "c"].iter().fold(first.clone(), |text, letter| {
        updated_description(&text, &letter.repeat(250))
    });
    assert_eq!(text.chars().count(), max);
    assert!(text.starts_with(&format!("{first}\n\nUpdate: {}", "a".repeat(250))));
    assert!(text.ends_with(more));
    // One update that just fits stays whole, with no line.
    let fits = "a".repeat(max - 450 - 56);
    assert!(updated_description(&first, &fits).ends_with(&format!("Update: {fits}")));
    // A later update that fits goes before that line.
    assert_eq!(
        updated_description(&format!("{once}{more}"), "It says goodbye."),
        format!("{once}\n\nUpdate: It says goodbye.{more}")
    );
    // A first text with no room for the line is never cut for it.
    let full = "é".repeat(max - 20);
    assert_eq!(updated_description(&full, "It says welcome."), full);
}
