//! Owning input capture against PostgreSQL and a mocked committed SDK stream; no callback/model.
use super::super::runtime_limits;
use super::super::snapshot_valid;
use super::*;

pub(crate) async fn exercise(state: &AppState, actor: Uuid, org: Uuid) -> anyhow::Result<()> {
    let id = Uuid::new_v4();
    let source = Uuid::new_v4();
    let work = Uuid::new_v4();
    let target = Uuid::new_v4();
    let outsider = Uuid::new_v4();
    let session = "wrun_runtime_limit_smoke";
    let request = json!({"requestId":format!("{session}:limit:input:100"),"kind":"session-limit","prompt":"Continue?","action":{"kind":"tool-call","toolName":"session_limit_continuation","callId":format!("{session}:limit:input:100"),"input":{"kind":"input","limit":99,"usedTokens":100}},"display":"confirmation","allowFreeform":false,"options":[{"description":"Grant a fresh token budget","id":"continue","label":"Approve","style":"primary"},{"description":"Stop now","id":"stop","label":"Stop","style":"danger"}]});
    // An actual internal callback emits only at/id, without any human delivery IDs.
    let event = json!({"type":"input.requested","meta":{"at":"2026-10-03T00:00:00Z","id":"runtime-limit-event"},"data":{"requests":[request.clone()]}});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let prior = studio_core::env::var("STUDIO_HARNESS_URL").ok();
    unsafe { std::env::set_var("STUDIO_HARNESS_URL", &origin) };
    let peer = axum::Router::new().route(
        "/eve/v1/session/{id}/stream",
        axum::routing::get(move || {
            let body = format!("{event}\n");
            async move { body }
        }),
    );
    let serving = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Unrelated actor')")
        .bind(outsider)
        .execute(&state.pool)
        .await?;
    for (resource, kind) in [
        (id, "conversation"),
        (source, "knowledge"),
        (work, "thread"),
        (target, "thread"),
    ] {
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,$3,$4)",
        )
        .bind(resource)
        .bind(org)
        .bind(kind)
        .bind(actor)
        .execute(&state.pool)
        .await?;
    }
    sqlx::query(
        "INSERT INTO intelligence_records(resource_id,title,body) VALUES($1,'Evidence','Fixture')",
    )
    .bind(source)
    .execute(&state.pool)
    .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,creator_id,creation_operation,harness_session_id,application_id,runtime_url,application_revision,execution_tenant,execution_project) VALUES($1,$2,$6,$3,'runtime-limit-smoke',$4,'system-agent',$5,'smoke-revision','broker-smoke','chief')")
        .bind(id).bind(org).bind(actor).bind(session).bind(&origin).bind(target).execute(&state.pool).await?;
    let mut context = browser_context(state, actor, org, Some(target)).await?;
    context.conversation_id = Some(id);
    for captured in [source, work] {
        sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,1,$4,$5)").bind(org).bind(id).bind(captured).bind(actor).bind(context.policy_revision).execute(&state.pool).await?;
    }
    sqlx::query("UPDATE resources SET version=2 WHERE id=$1")
        .bind(work)
        .execute(&state.pool)
        .await?;
    let target_version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(target)
        .fetch_one(&state.pool)
        .await?;
    let proof = json!({"authority":"emitting-step","scope":{"organizationId":org,"conversationId":id,"sessionId":session},"eventId":"runtime-limit-event","inputRequestIds":[request["requestId"]],"respondentId":actor,"targetId":target,"targetVersion":target_version,"policyRevision":context.policy_revision,"audience":context.audience});
    assert!(
        matches!(
            inputs_for(state, actor, id).await,
            Err(AppError::QuestionResponderUnavailable)
        ),
        "An internal callback with no committed emitting proof has no human delivery authority"
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_native_inputs WHERE conversation_id=$1",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(count, 0);
    sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload,state,context) VALUES($1,$2,$3,'system-agent:committed-runtime','runtime-limit-event','observe','input.requested','fixture','{}','complete',$4)")
        .bind(Uuid::new_v4()).bind(org).bind(id).bind(&proof).execute(&state.pool).await?;
    // A new review may capture this exact ordinary budget request after policy advances,
    // without rewriting its original emitting-step witness or approving changed artifacts.
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&state.pool)
        .await?;
    context = browser_context(state, actor, org, Some(target)).await?;
    context.conversation_id = Some(id);
    assert_ne!(proof["policyRevision"], context.policy_revision);
    let conversation = conversations::load(state, actor, id, "read").await?;
    let mut generic = request.clone();
    generic["kind"] = json!("tool-approval");
    let generic_event = json!({"type":"input.requested","meta":{"id":"runtime-limit-event"},"data":{"requests":[generic.clone()]}});
    assert!(
        matches!(
            native_respondent(
                state,
                &conversation,
                &[generic_event],
                generic["requestId"].as_str().unwrap(),
                &generic
            )
            .await,
            Err(AppError::Conflict(_))
        ),
        "An old emitting policy never rebinds a business approval"
    );
    let mut changed = request.clone();
    changed["action"]["input"]["limit"] = json!(98);
    let recorded = json!({"type":"input.requested","meta":{"id":"runtime-limit-event"},"data":{"requests":[request.clone()]}});
    assert!(
        matches!(
            native_respondent(
                state,
                &conversation,
                &[recorded],
                request["requestId"].as_str().unwrap(),
                &changed
            )
            .await,
            Err(AppError::Conflict(_))
        ),
        "Review must retain the exact original native request, not only its ID"
    );
    let mut tx = state.pool.begin().await?;
    for revision in [
        json!(0),
        json!(context.policy_revision + 1),
        json!("old-policy"),
    ] {
        let mut wrong = proof.clone();
        wrong["policyRevision"] = revision;
        assert!(
            !runtime_limits::rebind_initial_review(
                state,
                &mut tx,
                &context,
                &conversation,
                &request,
                &wrong
            )
            .await?
        );
    }
    tx.rollback().await?;
    // Reproduce the pre-0025 failure only in this disposable fixture schema.
    sqlx::query("ALTER TABLE intelligence_native_inputs DROP CONSTRAINT intelligence_native_inputs_delivery_ids_check")
        .execute(&state.pool).await?;
    sqlx::query("ALTER TABLE intelligence_native_inputs ADD CONSTRAINT intelligence_native_inputs_delivery_ids_check CHECK(cardinality(delivery_ids) BETWEEN 1 AND 100)")
        .execute(&state.pool).await?;
    match inputs_for(state, actor, id).await {
        Err(AppError::Database(error)) => assert_eq!(
            error
                .as_database_error()
                .and_then(|error| error.constraint()),
            Some("intelligence_native_inputs_delivery_ids_check")
        ),
        other => anyhow::bail!(
            "The legacy delivery constraint must reject internal callback capture: {other:?}"
        ),
    }
    sqlx::query("ALTER TABLE intelligence_native_inputs DROP CONSTRAINT intelligence_native_inputs_delivery_ids_check")
        .execute(&state.pool).await?;
    sqlx::query("ALTER TABLE intelligence_native_inputs ADD CONSTRAINT intelligence_native_inputs_delivery_ids_check CHECK(cardinality(delivery_ids) BETWEEN 0 AND 100)")
        .execute(&state.pool).await?;
    let cards = inputs_for(state, actor, id).await?;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["canReply"], true);
    let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    assert!(row.get::<Vec<String>, _>("delivery_ids").is_empty());
    assert_eq!(
        row.get::<i64, _>("policy_revision"),
        context.policy_revision
    );
    let retained: Value = sqlx::query_scalar("SELECT context FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND operation_id='runtime-limit-event'")
        .bind(org).bind(id).fetch_one(&state.pool).await?;
    assert_eq!(
        retained, proof,
        "The original native witness must remain unchanged"
    );
    let snapshot: Value = row.get("source_snapshot");
    assert_eq!(snapshot.as_array().unwrap().len(), 2);
    assert!(
        snapshot
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["sourceId"] == work.to_string() && entry["sourceVersion"] == 1)
    );
    assert_eq!(
        snapshot[0]["sourceVersion"], 1,
        "Never claim the unseen current version2"
    );
    let conversation = conversations::load(state, actor, id, "read").await?;
    let mut tx = state.pool.begin().await?;
    assert!(
        !snapshot_valid(state, &mut tx, &context, &snapshot).await?,
        "Generic product approvals remain version-bound"
    );
    assert!(
        runtime_limits::valid(state, &mut tx, &context, &conversation, &request, &snapshot).await?
    );
    for (key, value) in [
        ("kind", json!("tool-approval")),
        ("requestId", json!("another-root:limit:input:100")),
        ("allowFreeform", json!(true)),
    ] {
        let mut wrong = request.clone();
        wrong[key] = value;
        assert!(
            !runtime_limits::valid(state, &mut tx, &context, &conversation, &wrong, &snapshot)
                .await?
        );
    }
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Budget review','budget-review')",
    )
    .bind(project)
    .bind(org)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE resources SET project_id=$1 WHERE id=ANY($2)")
        .bind(project)
        .bind(vec![id, source, work, target])
        .execute(&mut *tx)
        .await?;
    let mcp = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(org, project, Uuid::new_v4())),
        ..state.clone()
    };
    assert!(
        runtime_limits::valid(&mcp, &mut tx, &context, &conversation, &request, &snapshot).await?,
        "A project-scoped MCP client can review its ordinary Discovery budget"
    );
    let other_project = AppState {
        authz: std::sync::Arc::new(
            state
                .authz
                .within_project(org, Uuid::new_v4(), Uuid::new_v4()),
        ),
        ..state.clone()
    };
    assert!(
        !runtime_limits::valid(
            &other_project,
            &mut tx,
            &context,
            &conversation,
            &request,
            &snapshot
        )
        .await?,
        "Budget review cannot escape the connector's project"
    );
    let mut external = context.clone();
    external.external_grant_id = Some(Uuid::new_v4());
    assert!(
        !runtime_limits::valid(
            state,
            &mut tx,
            &external,
            &conversation,
            &request,
            &snapshot
        )
        .await?
    );
    assert!(
        !runtime_limits::rebind_initial_review(
            state,
            &mut tx,
            &external,
            &conversation,
            &request,
            &proof
        )
        .await?
    );
    let mut other = context.clone();
    other.actor_id = outsider;
    assert!(
        input_reason_in_connection(state, &mut tx, &other, &conversation, &row)
            .await?
            .is_some()
    );
    let mut stale = context.clone();
    stale.policy_revision -= 1;
    assert_eq!(
        input_reason_in_connection(state, &mut tx, &stale, &conversation, &row).await?,
        Some("The session or authority changed.")
    );
    // An ordinary owner question survives unrelated policy changes too, while
    // approval requests and stale contexts retain their review boundary.
    let question = json!({"requestId":"ordinary-question","kind":"question","prompt":"Ask the teammate?","action":{"kind":"tool-call","toolName":"ask_question","callId":"ordinary-question","input":{}},"allowFreeform":true});
    assert!(current_question_review(&mut tx, &context, &conversation, &question).await?);
    assert!(!current_question_review(&mut tx, &stale, &conversation, &question).await?);
    // It says only that the session and the policy are current, for the person who started the
    // conversation. Who may answer is checked elsewhere: `exercise_outsider_answers`.
    let mut started_by_another = context.clone();
    started_by_another.initiating_actor_id = outsider;
    assert!(
        !current_question_review(&mut tx, &started_by_another, &conversation, &question).await?
    );
    assert!(!current_question_review(&mut tx, &external, &conversation, &question).await?);
    let mut approval = question.clone();
    approval["kind"] = json!("approval");
    assert!(!current_question_review(&mut tx, &context, &conversation, &approval).await?);
    let mut audience = context.clone();
    audience.audience.push(outsider);
    assert!(
        !runtime_limits::valid(
            state,
            &mut tx,
            &audience,
            &conversation,
            &request,
            &snapshot
        )
        .await?
    );
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=now() WHERE resource_id=$1")
        .bind(source)
        .execute(&mut *tx)
        .await?;
    assert!(
        !runtime_limits::valid(state, &mut tx, &context, &conversation, &request, &snapshot)
            .await?
    );
    assert!(
        runtime_limits::rebind_initial_review(
            state,
            &mut tx,
            &context,
            &conversation,
            &request,
            &proof
        )
        .await
        .is_err(),
        "Lost source access refuses a fresh budget review too"
    );
    tx.rollback().await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
        .bind(Uuid::new_v4()).bind(org).bind(source).bind(actor).execute(&mut *tx).await?;
    assert!(
        !runtime_limits::valid(state, &mut tx, &context, &conversation, &request, &snapshot)
            .await?
    );
    assert!(
        runtime_limits::rebind_initial_review(
            state,
            &mut tx,
            &context,
            &conversation,
            &request,
            &proof
        )
        .await
        .is_err()
    );
    tx.rollback().await?;
    assert!(inputs_for(state, outsider, id).await.is_err());
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&state.pool)
        .await?;
    let later = inputs_for(state, actor, id).await?;
    assert_eq!(later.len(), 1);
    assert_eq!(
        later[0]["canReply"], true,
        "An unchanged budget prompt remains answerable under freshly checked authority"
    );
    assert_eq!(
        later[0]["policyRevision"], context.policy_revision,
        "The original captured authority remains an immutable witness"
    );
    let mut current = browser_context(state, actor, org, Some(target)).await?;
    current.conversation_id = Some(id);
    let mut tx = state.pool.begin().await?;
    let ordinary_row = sqlx::query("SELECT (jsonb_populate_record(NULL::intelligence_native_inputs,to_jsonb(i)||jsonb_build_object('native_request',$2::jsonb,'source_snapshot',$3::jsonb))).* FROM intelligence_native_inputs i WHERE conversation_id=$1")
        .bind(id).bind(&question)
        .bind(json!([{"sourceId":source,"sourceVersion":1}]))
        .fetch_one(&mut *tx).await?;
    assert_eq!(
        input_reason_in_connection(state, &mut tx, &current, &conversation, &ordinary_row).await?,
        None,
        "The original owner can answer an unchanged question after unrelated policy changes"
    );
    sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1")
        .bind(source)
        .execute(&mut *tx)
        .await?;
    assert_eq!(
        input_reason_in_connection(state, &mut tx, &current, &conversation, &ordinary_row).await?,
        None,
        "An ordinary question approves nothing: a source it read that changed does not end it"
    );
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
        .bind(Uuid::new_v4()).bind(org).bind(source).bind(actor).execute(&mut *tx).await?;
    assert!(
        !runtime_limits::valid(
            state,
            &mut tx,
            &current,
            &conversation,
            &question,
            &json!([{"sourceId":source,"sourceVersion":1}]),
        )
        .await?,
        "Losing access to a source the question read still ends it"
    );
    tx.rollback().await?;
    Box::pin(exercise_mid_run_drift(state, actor, outsider, org, &origin)).await?;
    unsafe {
        match prior {
            Some(value) => std::env::set_var("STUDIO_HARNESS_URL", value),
            None => std::env::remove_var("STUDIO_HARNESS_URL"),
        }
    };
    serving.abort();
    Ok(())
}

async fn exercise_mid_run_drift(
    state: &AppState,
    actor: Uuid,
    outsider: Uuid,
    org: Uuid,
    origin: &str,
) -> anyhow::Result<()> {
    // Mid-run version drift on a cited cross-project resource:
    // - Pending `ask_question` captures cleanly (no Forbidden) and stays answerable: an ordinary
    //   question approves nothing, so a changed source does not end it. It retains observed
    //   `sourceVersion = 1`, which still fails the version-exact `snapshot_valid`.
    // - `tool-approval` and direct `capture_source_snapshot` still return `Err(AppError::Forbidden)`.
    let home_proj = Uuid::new_v4();
    let other_proj = Uuid::new_v4();
    for (proj, name, slug) in [
        (home_proj, "Drift Home", "drift-home"),
        (other_proj, "Drift Other", "drift-other"),
    ] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(proj)
            .bind(org)
            .bind(name)
            .bind(slug)
            .execute(&state.pool)
            .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
        )
        .bind(proj)
        .bind(org)
        .bind(actor)
        .execute(&state.pool)
        .await?;
    }
    let drift_conv = Uuid::new_v4();
    let drift_source = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)",
    )
    .bind(drift_conv)
    .bind(org)
    .bind(home_proj)
    .bind(actor)
    .execute(&state.pool)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)",
    )
    .bind(drift_source)
    .bind(org)
    .bind(other_proj)
    .bind(actor)
    .execute(&state.pool)
    .await?;
    let drift_session = "wrun_mid_run_drift_smoke";
    sqlx::query(
        "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id,runtime_url,application_revision,execution_tenant,execution_project) \
         VALUES($1,$2,$3,$4,'mcp-invocation-drift-smoke',$5,'system-agent',$6,'smoke-revision','broker-smoke','chief')",
    )
    .bind(drift_conv)
    .bind(org)
    .bind(home_proj)
    .bind(actor)
    .bind(drift_session)
    .bind(origin)
    .execute(&state.pool)
    .await?;
    let drift_conn = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
         VALUES($1,$2,$3,$4,'slack','drift-slack',$5,now() + interval '1 day')",
    )
    .bind(drift_conn)
    .bind(org)
    .bind(home_proj)
    .bind(actor)
    .bind(format!("hash-{drift_conn}"))
    .execute(&state.pool)
    .await?;
    let drift_install = Uuid::new_v4();
    let drift_link = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO chat_installs(id,org_id,project_id,provider,workspace_id,app_user_id,token_reference) \
         VALUES($1,$2,$3,'slack',$4,'UBOT','secret:drift-smoke-token')",
    )
    .bind(drift_install)
    .bind(org)
    .bind(home_proj)
    .bind(format!("T_{drift_install}"))
    .execute(&state.pool)
    .await?;
    sqlx::query(
        "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
         VALUES($1,$2,$3,$4,$5)",
    )
    .bind(drift_link)
    .bind(drift_install)
    .bind(format!("U_{drift_link}"))
    .bind(actor)
    .bind(drift_conn)
    .execute(&state.pool)
    .await?;
    sqlx::query(
        "INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) \
         VALUES($1,'D_DRIFT','1700000000.000100',$2,$3,$4)",
    )
    .bind(drift_install)
    .bind(drift_link)
    .bind(drift_conv)
    .bind(format!("ev-{drift_conv}"))
    .execute(&state.pool)
    .await?;

    let drift_fenced = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(org, home_proj, drift_conn)),
        ..state.clone()
    };
    let mut drift_ctx = browser_context(&drift_fenced, actor, org, Some(drift_conv)).await?;
    drift_ctx.conversation_id = Some(drift_conv);
    sqlx::query(
        "INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) \
         VALUES($1,$2,$3,1,$4,$5)",
    )
    .bind(org)
    .bind(drift_conv)
    .bind(drift_source)
    .bind(actor)
    .bind(drift_ctx.policy_revision)
    .execute(&state.pool)
    .await?;
    // Bump the cross-project cited resource's version mid-run (1 -> 2).
    sqlx::query("UPDATE resources SET version = 2 WHERE id = $1")
        .bind(drift_source)
        .execute(&state.pool)
        .await?;

    let drift_q_req = json!({
        "requestId": "drift-q-1",
        "kind": "question",
        "prompt": "Continue after drift?",
        "action": {"kind": "tool-call", "toolName": "ask_question", "callId": "drift-q-1", "input": {}},
        "allowFreeform": true
    });
    let drift_q_event = json!({
        "type": "input.requested",
        "meta": {"at": "2026-12-01T00:00:00Z", "id": "drift-q-event-1"},
        "data": {"requests": [drift_q_req.clone()]}
    });
    let drift_conv_ver: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id = $1")
        .bind(drift_conv)
        .fetch_one(&state.pool)
        .await?;
    let drift_q_proof = json!({
        "authority": "emitting-step",
        "scope": {"organizationId": org, "conversationId": drift_conv, "sessionId": drift_session},
        "eventId": "drift-q-event-1",
        "inputRequestIds": ["drift-q-1"],
        "respondentId": actor,
        "targetId": drift_conv,
        "targetVersion": drift_conv_ver,
        "policyRevision": drift_ctx.policy_revision,
        "audience": drift_ctx.audience
    });
    sqlx::query(
        "INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload,state,context) \
         VALUES($1,$2,$3,'system-agent:committed-runtime','drift-q-event-1','observe','input.requested','fixture','{}','complete',$4)",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(drift_conv)
    .bind(&drift_q_proof)
    .execute(&state.pool)
    .await?;

    let drift_history = json!({"events": [drift_q_event]});
    let open_after_drift =
        channel_requests_from_history(&drift_fenced, actor, drift_conv, &drift_history).await?;
    assert_eq!(
        open_after_drift
            .iter()
            .map(|request| request["requestId"].clone())
            .collect::<Vec<_>>(),
        vec![json!("drift-q-1")],
        "a drifted ordinary ask_question stays an open answerable request"
    );
    let ending_reason: Option<String> = sqlx::query_scalar(
        "SELECT reason FROM conversation_question_endings WHERE conversation_id = $1 AND input_request_id = 'drift-q-1'",
    )
    .bind(drift_conv)
    .fetch_optional(&state.pool)
    .await?;
    assert_eq!(
        ending_reason, None,
        "a changed source does not end an ordinary question"
    );
    let stored_snap: Value = sqlx::query_scalar(
        "SELECT source_snapshot FROM intelligence_native_inputs WHERE conversation_id = $1 AND input_request_id = 'drift-q-1'",
    )
    .bind(drift_conv)
    .fetch_one(&state.pool)
    .await?;
    assert!(
        stored_snap
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["sourceId"] == drift_source.to_string() && e["sourceVersion"] == 1),
        "drifted snapshot must retain observed sourceVersion=1, never stamp unseen version 2"
    );
    {
        let mut tx = state.pool.begin().await?;
        assert!(
            !snapshot_valid(&drift_fenced, &mut tx, &drift_ctx, &stored_snap).await?,
            "snapshot_valid must remain false after version drift"
        );
        let drifted = conversations::load(&drift_fenced, actor, drift_conv, "read").await?;
        assert!(
            runtime_limits::valid(
                &drift_fenced,
                &mut tx,
                &drift_ctx,
                &drifted,
                &drift_q_req,
                &stored_snap,
            )
            .await?,
            "an ordinary question's answer is still accepted after a source it read changed"
        );
        assert!(
            matches!(
                super::super::capture_source_snapshot(
                    &drift_fenced,
                    &mut tx,
                    &drift_ctx,
                    &json!({}),
                )
                .await,
                Err(AppError::Forbidden)
            ),
            "direct capture_source_snapshot must still return Forbidden on version drift"
        );
        tx.commit().await?;
    }

    // tool-approval on drifted resource must STILL return Err(AppError::Forbidden).
    let drift_approval_req = json!({
        "requestId": "drift-approval-1",
        "kind": "tool-approval",
        "prompt": "Approve drifted tool?",
        "action": {"kind": "tool-call", "toolName": "external_write", "callId": "drift-approval-1", "input": {}},
        "allowFreeform": false
    });
    let drift_approval_event = json!({
        "type": "input.requested",
        "meta": {"at": "2026-12-01T00:00:01Z", "id": "drift-approval-event-1"},
        "data": {"requests": [drift_approval_req.clone()]}
    });
    let drift_approval_proof = json!({
        "authority": "emitting-step",
        "scope": {"organizationId": org, "conversationId": drift_conv, "sessionId": drift_session},
        "eventId": "drift-approval-event-1",
        "inputRequestIds": ["drift-approval-1"],
        "respondentId": actor,
        "targetId": drift_conv,
        "targetVersion": drift_conv_ver,
        "policyRevision": drift_ctx.policy_revision,
        "audience": drift_ctx.audience
    });
    sqlx::query(
        "INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload,state,context) \
         VALUES($1,$2,$3,'system-agent:committed-runtime','drift-approval-event-1','observe','input.requested','fixture','{}','complete',$4)",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(drift_conv)
    .bind(&drift_approval_proof)
    .execute(&state.pool)
    .await?;
    let drift_approval_history = json!({"events": [drift_approval_event]});
    assert!(
        matches!(
            channel_requests_from_history(
                &drift_fenced,
                actor,
                drift_conv,
                &drift_approval_history
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "tool-approval must still return Forbidden on version drift"
    );
    Box::pin(exercise_outsider_answers(
        state,
        &drift_fenced,
        actor,
        outsider,
        org,
        home_proj,
        drift_conv,
    ))
    .await
}

/// An ordinary question that was asked under an older policy stays open to the person who asked,
/// and closed to a member of the organization who has neither the conversation nor its project,
/// by every way to answer. `fenced` is the asker's own view of the project.
async fn exercise_outsider_answers(
    state: &AppState,
    fenced: &AppState,
    actor: Uuid,
    outsider: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> anyhow::Result<()> {
    // A member, so that no answer is refused only because the person is unknown here.
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(outsider)
        .execute(&state.pool)
        .await?;
    for resource in [project, id] {
        assert!(
            matches!(
                state.authz.check(outsider, org, resource, "read").await,
                Err(AppError::Forbidden)
            ),
            "the member has no access to the conversation or its project"
        );
    }
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&state.pool)
        .await?;
    let question = "drift-q-1";
    let row = sqlx::query(
        "SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id=$2",
    )
    .bind(id)
    .bind(question)
    .fetch_one(&state.pool)
    .await?;
    let conversation = conversations::authorized(fenced, actor, id, "read").await?;
    let asker = input_context(fenced, actor, &conversation, false).await?;
    assert!(
        row.get::<i64, _>("policy_revision") < asker.policy_revision,
        "the question was captured under an older policy"
    );
    assert_eq!(
        input_reason(fenced, &asker, &conversation, &row).await?,
        None,
        "the person who asked can still answer"
    );

    // The checks of the answer itself, even if the conversation had let the outsider in as
    // someone who takes part in its Slack thread. Their context carries the starter, so the
    // session and policy are current and only their own access can refuse them.
    let mut entered = conversation.clone();
    entered.reader = true;
    entered.steers = true;
    let context = input_context(state, outsider, &entered, true).await?;
    assert_eq!(
        (context.actor_id, context.initiating_actor_id),
        (outsider, actor)
    );
    let mut tx = state.pool.begin().await?;
    assert!(
        current_question_review(&mut tx, &context, &entered, &row.get("native_request")).await?
    );
    assert_eq!(
        input_reason_in_connection(state, &mut tx, &context, &entered, &row).await?,
        Some("You cannot reply to this question."),
        "someone without the project cannot answer a question asked under an older policy"
    );
    assert_eq!(
        typed_refusal(state, &mut tx, outsider, &entered, &row).await?,
        Some(ASK_AN_EDITOR),
        "nor answer it in their own words"
    );
    tx.rollback().await?;

    // The web, then what Slack and a connected agent call, with one answer and with several.
    let web = Box::pin(reply_as(
        state,
        outsider,
        id,
        Reply {
            input_request_id: question.into(),
            operation_id: "outsider-web".into(),
            value: json!({"text":"Continue."}),
        },
    ))
    .await;
    assert!(matches!(web, Err(AppError::Forbidden)), "{web:?}");
    let channel = Box::pin(channel_reply(
        state,
        outsider,
        id,
        question,
        "outsider-channel",
        "Continue.",
    ))
    .await;
    assert!(matches!(channel, Err(AppError::Forbidden)), "{channel:?}");
    let typed = Box::pin(check_typed(state, outsider, id, &[(question, "Continue.")])).await;
    assert!(matches!(typed, Err(AppError::Forbidden)), "{typed:?}");
    for client in ["slack", "claude-code"] {
        let grant = crate::agent_access::Grant {
            id: Uuid::new_v4(),
            actor_id: outsider,
            org_id: org,
            project_id: project,
            client_id: client.into(),
        };
        let answered = Box::pin(crate::integrations::external_agents::execute(
            state,
            &grant,
            "chief.update",
            &json!({"invocationId":id,"responses":[{"requestId":question,"text":"Continue."}]}),
        ))
        .await;
        assert!(
            matches!(answered, Err(AppError::NotFound)),
            "{client}: {answered:?}"
        );
    }
    let kept: (String, Option<String>, Option<Uuid>) = sqlx::query_as(
        "SELECT state,reply_operation_id,replied_by FROM intelligence_native_inputs WHERE id=$1",
    )
    .bind(row.get::<Uuid, _>("id"))
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(
        kept,
        ("pending".into(), None, None),
        "no refused answer was recorded"
    );
    sqlx::query("DELETE FROM memberships WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(outsider)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// The cards `GET /api/v1/conversations/{id}/inputs` answers for `actor`.
async fn inputs_for(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Vec<Value>> {
    native_inputs(
        state,
        actor,
        &conversations::load(state, actor, id, "read").await?,
    )
    .await
}
