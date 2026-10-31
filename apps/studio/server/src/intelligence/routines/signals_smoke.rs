//! Own approval, exact native transport ceiling and confirmed-effect closure; no provider/Run effects.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;
async fn native(
    state: &AppState,
    ctx: &ExecutionContext,
    cap: &str,
    args: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let conversation = ctx.conversation_id.unwrap();
    let now = Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"adam","aud":"studio-tools","iat":now,"exp":now+60,"sub":format!("studio:{}:{conversation}",ctx.organization_id),"organization_id":ctx.organization_id,"actor_id":ctx.actor_id,"conversation_id":conversation,"session_id":"signals-closure-fixture"}),
        &jsonwebtoken::EncodingKey::from_secret(
            studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
        ),
    )?;
    let response = crate::intelligence::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/internal/agent/conversations/{conversation}/operations"
                ))
                .header("content-type", "application/json")
                .header("x-adam-tool-assertion", token)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::from(
                    json!({"capability":cap,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let result = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    Ok((status, result))
}
async fn watchdog(state: &AppState, cap: &str, args: Value) -> anyhow::Result<Value> {
    let now = Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"system-agent","aud":"studio-broker","sub":"system-agent-channel-broker","iat":now,"exp":now+60,"capability":cap}),
        &jsonwebtoken::EncodingKey::from_secret(
            studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
        ),
    )?;
    let response = crate::intelligence::broker::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/agent/broker")
                .header("content-type", "application/json")
                .header("x-system-broker-assertion", token)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::from(
                    json!({"capability":cap,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    anyhow::ensure!(status == StatusCode::OK, "watchdog {status}: {result}");
    Ok(result)
}
pub(crate) async fn run(
    state: &AppState,
    ctx: &ExecutionContext,
    routine: Uuid,
    _inbox: Uuid,
    _event: &Value,
    _reference: &Value,
) -> anyhow::Result<()> {
    let pool = &state.pool;
    let routine_row = sqlx::query("SELECT * FROM intelligence_routines WHERE id=$1")
        .bind(routine)
        .fetch_one(pool)
        .await?;
    let grant: Uuid = routine_row.get("grant_id");
    let target: Uuid = routine_row.get("target_id");
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=NULL WHERE id=$1")
        .bind(grant)
        .execute(pool)
        .await?;
    // Public routine.create cannot alias the approved subscription or replace its frozen scope.
    let mut approved_args = routine_row.get::<Value, _>("arguments");
    approved_args
        .as_object_mut()
        .unwrap()
        .remove("_foundryExternalGrantId");
    let create = json!({"grantId":grant,"targetId":target,"action":"agent.invoke","timezone":null,"localTime":null,"weekdays":null,"trigger":routine_row.get::<Value,_>("trigger"),"arguments":approved_args,"maxTokens":routine_row.get::<i64,_>("max_tokens"),"maxAttempts":1,"operationId":routine_row.get::<String,_>("operation_id")});
    let grant_ctx = ExecutionContext {
        automation_grant_id: Some(grant),
        ..ctx.clone()
    };
    assert_eq!(
        execute(state, &grant_ctx, "routine.create", create.clone()).await?["id"],
        routine.to_string()
    );
    for field in ["operationId", "trigger", "arguments"] {
        let mut forged = create.clone();
        forged[field] = match field {
            "operationId" => json!("alias-subscription"),
            "trigger" => {
                let mut value = forged[field].clone();
                value["binding"]["startCursor"] = json!(Uuid::new_v4());
                value
            }
            _ => json!({"task":"Different scope"}),
        };
        assert!(
            execute(state, &grant_ctx, "routine.create", forged)
                .await
                .is_err()
        );
    }
    assert!(
        execute(
            state,
            &grant_ctx,
            "routine.claim",
            json!({"id":routine,"operationId":"calendar-must-not-claim-event"})
        )
        .await
        .is_err()
    );
    // Bind the already-admitted invocation, using fixture-only native identity; no SDK session is created.
    let invocation: Uuid = sqlx::query_scalar(
        "SELECT invocation_id FROM intelligence_routine_occurrences WHERE routine_id=$1",
    )
    .bind(routine)
    .fetch_one(pool)
    .await?;
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)").bind(conversation).bind(ctx.organization_id).bind(target).bind(ctx.project_id).bind(ctx.actor_id).execute(pool).await?;
    // The fixture native root retains the exact owner frozen by the approved occurrence.
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id,isolated,harness_session_id,automation_grant_id,runtime_url,application_revision,execution_tenant,execution_project) SELECT $1,$2,$3,$4,$5,'signals-closure-fixture',runtime_owner->>'applicationId',true,'signals-closure-fixture',$6,runtime_owner->>'runtimeUrl',runtime_owner->>'applicationRevision',runtime_owner->>'tenantId',runtime_owner->>'projectId' FROM intelligence_invocations WHERE id=$7 AND org_id=$2 AND runtime_owner IS NOT NULL")
        .bind(conversation).bind(ctx.organization_id).bind(target).bind(ctx.project_id).bind(ctx.actor_id).bind(grant).bind(invocation).execute(pool).await?;
    sqlx::query("UPDATE intelligence_invocations SET state='running',work_ref=work_ref||jsonb_build_object('conversationId',$2::text,'sessionId','signals-closure-fixture','dispatchAccepted',true) WHERE id=$1").bind(invocation).bind(conversation.to_string()).execute(pool).await?;
    sqlx::query("UPDATE intelligence_routine_occurrences SET conversation_id=$2,session_id='signals-closure-fixture' WHERE invocation_id=$1").bind(invocation).bind(conversation).execute(pool).await?;
    let native_ctx = ExecutionContext {
        conversation_id: Some(conversation),
        automation_grant_id: Some(grant),
        ..ctx.clone()
    };
    let mut capture = pool.begin().await?;
    crate::intelligence::guidance::capture_automation_sources_in_tx(
        state,
        &mut capture,
        &native_ctx,
        grant,
        conversation,
    )
    .await?;
    capture.commit().await?;
    let (status, context) = native(state, &native_ctx, "context", json!({})).await?;
    assert_eq!(status, StatusCode::OK, "initial context {context}");
    let caps = context["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|cap| cap == "workspace.command"));
    for cap in [
        "workspace.create_thread",
        "goals.put",
        "knowledge.put",
        "decision.create",
        "outreach.prepare",
        "outbound.prepare",
        "workspace.action.build",
        "workspace.action.answer_question",
    ] {
        assert!(!caps.iter().any(|v| v == cap));
        assert_eq!(
            native(state, &native_ctx, cap, json!({})).await?.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        native(
            state,
            &native_ctx,
            "workspace.command",
            json!({"action":"build"})
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let reference: Value =
        sqlx::query_scalar("SELECT work_ref FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(pool)
            .await?;
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(target)
        .fetch_one(pool)
        .await?;
    let args = json!({"threadId":target,"action":"feedback","operationId":"signals-own-feedback-fixture","expectedVersion":version,"payload":{"commit":reference["signalEvent"]["acceptedCommit"],"findingIds":[reference["signalEvent"]["findingId"]],"body":"Fixture bounded feedback"}});
    // Cancellation wins while prepare waits for the organization authority lock.
    let mut cancellation = pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(ctx.organization_id)
        .fetch_one(&mut *cancellation)
        .await?;
    let owned_state = state.clone();
    let owned_ctx = native_ctx.clone();
    let owned_args = args.clone();
    let mut preparing = tokio::spawn(async move {
        c::signal_closure::prepare(&owned_state, &owned_ctx, &owned_args).await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut preparing)
            .await
            .is_err()
    );
    sqlx::query("UPDATE intelligence_invocations SET state='cancelled' WHERE id=$1")
        .bind(invocation)
        .execute(&mut *cancellation)
        .await?;
    cancellation.commit().await?;
    assert!(preparing.await?.is_err());
    sqlx::query("UPDATE intelligence_invocations SET state='running' WHERE id=$1")
        .bind(invocation)
        .execute(pool)
        .await?;
    let intent = c::signal_closure::prepare(state, &native_ctx, &args).await?;
    // A receipt for another operation cannot authorize closure, nor can an unconfirmed effect.
    assert!(
        c::signal_closure::record(state, &native_ctx, &intent)
            .await
            .is_err()
    );
    let patch = json!({"backend":{"horde":{"fixtureConfirmed":true}}});
    let command = json!({"threadId":target,"action":"feedback","payload":args["payload"],"expectedVersion":version});
    sqlx::query("INSERT INTO commands(org_id,actor_id,operation_id,kind,payload_hash,request,state,result) VALUES($1,$2,$3,'external:feedback','fixture',$4,'complete',$5)")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(args["operationId"].as_str().unwrap()).bind(command).bind(&patch).execute(pool).await?;
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,result) VALUES($1,$2,$3,$4,'feedback','fixture',$5,'complete',$6)")
        .bind(ctx.organization_id).bind(target).bind(ctx.actor_id).bind(args["operationId"].as_str().unwrap()).bind(&args["payload"]).bind(&patch).execute(pool).await?;
    sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1")
        .bind(target)
        .execute(pool)
        .await?;
    // Generic grant/source authorization still rejects the changed baseline.
    let mut tx = pool.begin().await?;
    assert!(
        c::grant_authorized(state, &mut tx, &native_ctx, grant, target, "agent.invoke")
            .await
            .is_err()
    );
    tx.rollback().await?;
    // Simulated restart/lost result: owning receipts and postversion exist; marker was never written.
    assert!(
        sqlx::query_scalar::<_, Value>("SELECT work_ref FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(pool)
            .await?["signalClosure"]
            .is_null()
    );
    // The periodic watchdog must be the FIRST recovery caller: false would cancel this valid session.
    let recovered = watchdog(
        state,
        "invocation.status",
        json!({"invocationId":invocation}),
    )
    .await?;
    assert_eq!(
        recovered["active"], true,
        "first watchdog recovery {recovered}"
    );
    assert_eq!(recovered["sessionId"], "signals-closure-fixture");
    let cancellations = watchdog(state, "invocation.cancellations", json!({})).await?;
    assert!(
        !cancellations["cancellations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["invocationId"] == invocation.to_string())
    );
    let (status, context) = native(state, &native_ctx, "context", json!({})).await?;
    assert_eq!(status, StatusCode::OK, "closing context {context}");
    assert_eq!(
        context["capabilities"],
        json!(["invocation.get", "invocation.finish"])
    );
    for cap in [
        "memory.recall",
        "workspace.context",
        "research.search",
        "knowledge.search",
        "workspace.command",
        "specialist.register",
    ] {
        assert_eq!(
            native(state, &native_ctx, cap, json!({})).await?.0,
            StatusCode::FORBIDDEN
        );
    }
    let mut wrong = intent.clone();
    wrong["operationId"] = json!("other-operation");
    assert!(
        c::signal_closure::record(state, &native_ctx, &wrong)
            .await
            .is_err()
    );
    sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1")
        .bind(target)
        .execute(pool)
        .await?;
    assert_eq!(
        native(state, &native_ctx, "context", json!({})).await?.0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE resources SET version=version-1 WHERE id=$1")
        .bind(target)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(pool)
        .await?;
    assert_eq!(
        native(state, &native_ctx, "context", json!({})).await?.0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=NULL WHERE id=$1")
        .bind(grant)
        .execute(pool)
        .await?;
    // Exercise original provider callback admission without contacting any provider.
    let call = Uuid::new_v4();
    let scope = json!({"organizationId":ctx.organization_id,"actorId":ctx.actor_id,"conversationId":conversation,"sessionId":"signals-closure-fixture","externalGrantId":null});
    let reserved=crate::intelligence::budgets::execute(state,"budget.reserve",json!({"scope":scope,"callId":call,"requestHash":"a".repeat(64),"provider":"fixture","modelId":"fixture","inputBytes":100,"inputTokens":10,"requestedOutputTokens":20})).await?;
    assert_eq!(reserved["policy"]["invocationId"], invocation.to_string());
    crate::intelligence::budgets::execute(
        state,
        "budget.settle",
        json!({"scope":scope,"callId":call,"inputTokens":10,"outputTokens":5}),
    )
    .await?;
    let approved_refs: Value = sqlx::query_scalar(
        "SELECT source_refs FROM intelligence_automation_requests WHERE grant_id=$1",
    )
    .bind(grant)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        approved_refs
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == target.to_string())
            .unwrap()["version"],
        version
    );
    // Finish uses only already-approved source versions and the same confirmed operation.
    let refs:Value=sqlx::query_scalar("SELECT source_refs FROM intelligence_automation_requests WHERE grant_id=$1 AND state='authorized'").bind(grant).fetch_one(pool).await?;
    let mut finish_refs = Vec::new();
    for source in refs.as_array().unwrap() {
        if source["closureOnly"] == true {
            continue;
        }
        let id = c::id(source, "id")?;
        let v = if id == target {
            version + 1
        } else {
            source["version"].as_i64().unwrap()
        };
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT source_version FROM intelligence_context_sources WHERE conversation_id=$1 AND source_id=$2").bind(conversation).bind(id).fetch_one(pool).await?,v);
        finish_refs.push(json!({"resourceId":id,"version":v}));
    }
    let finish = json!({"invocationId":invocation,"operationId":"signals-finish-fixture","summary":"Owning feedback confirmed; no Run completion asserted.","sourceRefs":finish_refs,"receiptRefs":[args["operationId"]]});
    let (status, result) = native(state, &native_ctx, "invocation.finish", finish).await?;
    assert_eq!(status, StatusCode::OK, "finish {result}");
    assert_eq!(result["state"], "completion_pending");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(pool)
            .await?,
        "running"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM intelligence_model_calls")
            .fetch_one(pool)
            .await?,
        1
    );
    Ok(())
}
