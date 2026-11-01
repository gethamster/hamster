//! Real owning PostgreSQL and HTTP boundaries; no model call or live repository write.
use super::*;
use crate::intelligence::guidance;
use sha2::Digest;
#[path = "supervisor_smoke.rs"]
mod supervisor_smoke;
pub(super) async fn exercise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    _target: Uuid,
) -> anyhow::Result<()> {
    let project_context =
        crate::intelligence::browser_context(state, actor, org, Some(org)).await?;
    let project = crate::intelligence::organization::execute(
        state,
        &project_context,
        "organization.create_project",
        json!({"operationId":format!("maintenance-project-{}",Uuid::new_v4()),
        "name":"Adam upstream maintenance"}),
    )
    .await?;
    let target = c::id(&project, "id")?;
    sqlx::query("UPDATE projects SET backend_tenant_id='upstream-fixture',backend_project_id='upstream-fixture' WHERE id=$1")
        .bind(target).execute(&state.pool).await?;
    let ctx = crate::intelligence::browser_context(state, actor, org, Some(target)).await?;
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(target)
        .fetch_one(&state.pool)
        .await?;
    let policy = format!("maintenance-{}", Uuid::new_v4());
    let marker = json!({"policyId":policy,"policyRevision":1,"upstreamRepositories":["vercel/ai","vercel/chat","vercel/eve"],
        "budget":{"reference":"worker-budget-fixture","max_model_calls":10,"max_input_bytes":262144,"max_output_bytes":65536}});
    let arguments = if let Some(path) = std::env::var_os("SYSTEM_MAINTENANCE_ORIGINAL_ARGUMENTS") {
        let mut arguments: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        arguments
            .as_object_mut()
            .unwrap()
            .remove("_studioExternalGrantId");
        arguments
    } else {
        json!({"prompt":"Maintain Adam from the exact upstream ledger.","upstreamMaintenance":marker})
    };
    let marker = arguments["upstreamMaintenance"].clone();
    let policy = marker["policyId"].as_str().unwrap();
    let proposal = json!({"operationId":Uuid::new_v4(),"targetId":target,"targetVersion":version,"action":"agent.invoke","intent":"routine",
        "arguments":arguments,
        "expiresAt":Utc::now()+chrono::Duration::days(2),"maxInvocations":3,"maxAttempts":1,"budgetKind":"bounded_calls",
        "maxModelCalls":20,"maxInputBytes":262144,"maxOutputBytes":65536,"timezone":"America/Los_Angeles","localTime":"23:00","weekdays":[1,2,3,4,5,6,7]});
    let request = guidance::execute(state, &ctx, "automation.request", proposal).await?;
    let authorized = guidance::execute(
        state,
        &ctx,
        "automation.authorize",
        json!({"id":request["id"],"decision":"authorize"}),
    )
    .await?;
    let routine = c::id(&authorized["workRef"], "id")?;
    let grant = c::id(&authorized, "grantId")?;
    sqlx::query(
        "UPDATE intelligence_routines SET next_due_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(routine)
    .execute(&state.pool)
    .await?;
    let claims = ok(
        state,
        "routine.claim",
        json!({"limit":20,"leaseSeconds":120,"allowModel":true}),
    )
    .await?;
    let claim = claims["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["routineId"] == routine.to_string())
        .unwrap();
    let invocation = c::id(claim, "invocationId")?;
    ok(state,"routine.bind",json!({"routineId":routine,"invocationId":invocation,"leaseId":claim["leaseId"],"conversationId":claim["conversationId"],"sessionId":"upstream-maintenance-fixture"})).await?;
    let (_, native, _) = invocations::context(state, invocation).await?;
    let now = Utc::now().timestamp();
    let claims = serde_json::from_value(json!({"exp":now+60,"iat":now,
        "sub":format!("studio:{org}:{}",claim["conversationId"].as_str().unwrap()),
        "organization_id":org,"conversation_id":claim["conversationId"],"actor_id":actor,
        "session_id":"upstream-maintenance-fixture"}))?;
    let verified = crate::intelligence::native_context(state, &claims, false).await?;
    let sources = json!({"vercel/ai":"a".repeat(40),"vercel/chat":"b".repeat(40),"vercel/eve":"c".repeat(40)});
    let collected_until = Utc::now().timestamp();
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('upstreamMaintenanceSources',$2::jsonb,'upstreamMaintenanceCollectedUntil',$3::bigint) WHERE id=$1").bind(invocation).bind(&sources).bind(collected_until).execute(&state.pool).await?;
    supervisor_projection(state, &ctx, &verified, claim, &marker, grant, routine).await?;
    export_budget_fixture(state, &verified, claim).await?;
    let binding = crate::intelligence::upstream_maintenance::for_command(state, &native, "build")
        .await?
        .unwrap();
    assert_eq!(json!(binding)["upstreams"], sources);
    assert_eq!(binding.automation_grant_id, grant);
    assert_eq!(binding.routine_id, routine);
    assert_eq!(binding.collected_until, collected_until);
    assert_eq!(
        json!(
            crate::intelligence::upstream_maintenance::for_command(state, &native, "build")
                .await?
                .unwrap()
        ),
        json!(binding)
    );
    let replacement = ExecutionContext {
        conversation_id: Some(Uuid::new_v4()),
        ..native.clone()
    };
    assert!(
        crate::intelligence::upstream_maintenance::for_command(state, &replacement, "build")
            .await
            .is_err()
    );
    let service_secret = "isolated-upstream-maintenance-service-credential";
    unsafe {
        std::env::set_var("STUDIO_MAINTENANCE_AUTHORITY_TOKEN", service_secret);
    }
    let check = |invocation: Uuid, credential: &str| {
        let request = Request::builder()
            .uri(format!(
                "/internal/upstream-maintenance/{policy}/authorization"
            ))
            .header("authorization", format!("Bearer {credential}"))
            .header("x-upstream-maintenance-invocation", invocation.to_string())
            .header("x-upstream-maintenance-occurrence", &binding.occurrence_id)
            .body(Body::empty())
            .unwrap();
        crate::intelligence::router()
            .with_state(state.clone())
            .oneshot(request)
    };
    assert_eq!(
        check(invocation, "wrong").await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        check(Uuid::new_v4(), service_secret).await?.status(),
        StatusCode::FORBIDDEN
    );
    let mut dispatch_guard = state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
        .bind(org)
        .fetch_one(&mut *dispatch_guard)
        .await?;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        check(invocation, service_secret),
    )
    .await??;
    dispatch_guard.commit().await?;
    let status = response.status();
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    anyhow::ensure!(status == StatusCode::OK, "authority {status}: {body}");
    assert_eq!(body["invocation_id"], invocation.to_string());
    assert_eq!(body["upstreams"], sources);
    assert_eq!(body["collected_until"], collected_until);
    // Routine approval is historical; unrelated policy changes must not revoke a
    // still-authorized worker. Revalidate actual current rights on every callback.
    let approved_revision: i64 =
        sqlx::query_scalar("SELECT policy_revision FROM intelligence_routines WHERE id=$1")
            .bind(routine)
            .fetch_one(&state.pool)
            .await?;
    let current_revision: i64 = sqlx::query_scalar(
        "UPDATE organizations SET auth_revision=auth_revision+20 WHERE id=$1 RETURNING auth_revision",
    )
    .bind(org)
    .fetch_one(&state.pool)
    .await?;
    assert!(current_revision > approved_revision);
    let continued = check(invocation, service_secret).await?;
    assert_eq!(
        continued.status(),
        StatusCode::OK,
        "unrelated authorization revision must preserve current worker authority"
    );
    let continued: Value = serde_json::from_slice(&to_bytes(continued.into_body(), 65536).await?)?;
    assert_eq!(
        continued, body,
        "approval, expiry, and frozen sources cannot be renewed"
    );
    let stored_revision: i64 =
        sqlx::query_scalar("SELECT policy_revision FROM intelligence_routines WHERE id=$1")
            .bind(routine)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(stored_revision, approved_revision);

    let deny_role = Uuid::new_v4();
    let deny_grant = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Maintenance execute denial',ARRAY['execute'])")
        .bind(deny_role).bind(org).execute(&state.pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'deny')")
        .bind(deny_grant).bind(org).bind(target).bind(actor).bind(deny_role).execute(&state.pool).await?;
    state.authz.check(actor, org, target, "read").await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::FORBIDDEN,
        "current execute denial must fence the historical approval"
    );
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(deny_grant)
        .execute(&state.pool)
        .await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::OK
    );

    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&state.pool)
        .await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE memberships SET active=true WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&state.pool)
        .await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::OK
    );

    // Later owning actions use a refreshed context, retaining the concurrent-policy fence.
    let ctx = crate::intelligence::browser_context(state, actor, org, Some(target)).await?;
    let (_, native, _) = invocations::context(state, invocation).await?;
    // The owning cancellation fixture proves natural expiry and atomic settlement. This
    // owning HTTP fixture verifies that its same failed/confirmed verdict ends supervision
    // admission while preserving an independently admitted worker's original authority.
    for outcome in ["complete", "failed"] {
        sqlx::query("UPDATE intelligence_invocations SET state=$2,work_ref=work_ref||jsonb_build_object('cancelConfirmed',$3::boolean),result=$4 WHERE id=$1")
            .bind(invocation).bind(outcome).bind(outcome == "failed")
            .bind(if outcome == "failed" { json!({"reason":"supervision_deadline_expired","scope":"supervision","nativeCancellationConfirmed":true}) } else { Value::Null })
            .execute(&state.pool).await?;
        let continued = check(invocation, service_secret).await?;
        assert_eq!(continued.status(), StatusCode::OK);
        let continued: Value =
            serde_json::from_slice(&to_bytes(continued.into_body(), 65536).await?)?;
        assert_eq!(
            continued, body,
            "worker authority, budget and expiry cannot be renewed by settlement"
        );
        assert!(
            crate::intelligence::upstream_maintenance::for_command(state, &native, "build")
                .await
                .is_err()
        );
    }
    // Exercise explicit cancellation independently on the active fixture. Canonical
    // failed outcomes remain immutable and cannot be retroactively cancelled.
    sqlx::query("UPDATE intelligence_invocations SET state='running',work_ref=work_ref-'cancelConfirmed',result=NULL WHERE id=$1")
        .bind(invocation)
        .execute(&state.pool)
        .await?;
    c::execute(state, &ctx, "invocation.cancel", json!({"id":invocation})).await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::FORBIDDEN
    );
    // Restore only the failed test fixture so pause and revocation are tested independently.
    sqlx::query("UPDATE intelligence_invocations SET state='failed' WHERE id=$1")
        .bind(invocation)
        .execute(&state.pool)
        .await?;
    routines::execute(
        state,
        &ctx,
        "routine.pause",
        json!({"id":routine,"paused":true}),
    )
    .await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::FORBIDDEN
    );
    routines::execute(
        state,
        &ctx,
        "routine.pause",
        json!({"id":routine,"paused":false}),
    )
    .await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::OK
    );
    c::execute(state, &ctx, "automation.grant.revoke", json!({"id":grant})).await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::FORBIDDEN
    );
    unsafe {
        std::env::remove_var("STUDIO_MAINTENANCE_AUTHORITY_TOKEN");
    }
    Ok(())
}

/// The existing signed claim and owning workspace supply the whole bootstrap.
/// This regression intentionally reaches existing behavior before any new helper exists.
async fn supervisor_projection(
    state: &AppState,
    ordinary: &ExecutionContext,
    native: &ExecutionContext,
    claim: &Value,
    marker: &Value,
    grant: Uuid,
    routine: Uuid,
) -> anyhow::Result<()> {
    let snapshot = |routine: Uuid, grant: Uuid| {
        sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('routine',to_jsonb(r),'grant',to_jsonb(g),'invocation',to_jsonb(i),'request',to_jsonb(a)) FROM intelligence_routines r JOIN intelligence_automation_grants g ON g.id=r.grant_id JOIN intelligence_routine_occurrences o ON o.routine_id=r.id JOIN intelligence_invocations i ON i.id=o.invocation_id JOIN intelligence_automation_requests a ON a.grant_id=g.id WHERE r.id=$1 AND g.id=$2")
            .bind(routine).bind(grant).fetch_one(&state.pool)
    };
    let before = snapshot(routine, grant).await?;
    let projected = crate::intelligence::execute(state, native, "context", json!({})).await?;
    let ordinary_before = serde_json::to_value(ordinary)?;
    let ordinary_after =
        crate::intelligence::execute(state, ordinary, "context", json!({})).await?;
    assert_eq!(
        ordinary_after, ordinary_before,
        "ordinary context must remain unchanged"
    );
    assert_eq!(
        snapshot(routine, grant).await?,
        before,
        "projection cannot mutate stored authority, arguments, counters or identities"
    );
    assert_eq!(
        claim["context"]["arguments"],
        before["routine"]["arguments"]
    );
    assert_eq!(
        claim["context"]["arguments"],
        before["invocation"]["arguments"]
    );
    let bootstrap = &claim["context"]["maintenance"];
    assert_eq!(
        bootstrap["schemaVersion"], 1,
        "approved maintenance claim needs a compact owning bootstrap"
    );
    assert_eq!(bootstrap["skill"], "upstream-maintenance");
    assert_eq!(bootstrap["policy"], *marker);
    assert_eq!(bootstrap["invocationId"], claim["invocationId"]);
    assert_eq!(bootstrap["routineId"], routine.to_string());
    assert_eq!(bootstrap["automationGrantId"], grant.to_string());
    assert_eq!(bootstrap["target"]["id"], before["routine"]["target_id"]);
    let target: Uuid = before["routine"]["target_id"].as_str().unwrap().parse()?;
    let current: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(target)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(bootstrap["target"]["version"], current);
    assert_eq!(bootstrap["target"]["kind"], "project");
    assert_eq!(bootstrap["projectBinding"]["projectId"], target.to_string());
    assert_eq!(
        bootstrap["projectBinding"]["backendProjectId"],
        "upstream-fixture"
    );
    assert_eq!(bootstrap["projectBinding"]["tenantId"], "upstream-fixture");
    assert!(
        bootstrap["work"].is_array(),
        "bootstrap must distinguish an empty work inventory from unavailable evidence"
    );
    assert_eq!(
        bootstrap["runtimeOwner"],
        before["invocation"]["runtime_owner"]
    );
    assert_eq!(
        bootstrap["expiresAt"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<Utc>>()?,
        before["grant"]["expires_at"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<Utc>>()?
    );
    let instructions = bootstrap["instructions"].as_str().unwrap();
    for required in [
        "reconcile",
        "collect",
        "check",
        "report",
        "task_summary.upstream_maintenance.binding",
        "--heads-file",
        "--resume",
    ] {
        assert!(
            instructions.contains(required),
            "bootstrap omitted {required}"
        );
    }
    let caps = projected["capabilities"].as_array().unwrap();
    for allowed in caps {
        assert!(
            native.capabilities.iter().any(|cap| allowed == cap),
            "projection added authority"
        );
    }
    for retained in [
        "workspace.context",
        "workspace.create_thread",
        "workspace.command",
        "guidance.package",
        "invocation.get",
        "invocation.finish",
    ] {
        assert!(
            caps.iter().any(|cap| cap == retained),
            "missing existing maintenance operation {retained}"
        );
    }
    for removed in [
        "workspace.orient",
        "knowledge.search",
        "organization.list",
        "people.list",
        "research.search",
        "goals.list",
        "automation.request",
    ] {
        assert!(
            !caps.iter().any(|cap| cap == removed),
            "broad discovery remains visible: {removed}"
        );
    }
    let original = serde_json::to_value(native)?;
    for (key, value) in original.as_object().unwrap() {
        if key != "capabilities" {
            assert_eq!(
                &projected[key], value,
                "strict context field changed: {key}"
            );
        }
    }
    assert_eq!(
        projected.as_object().unwrap().len(),
        original.as_object().unwrap().len(),
        "SDK20 strict ExecutionContext forbids new fields"
    );
    let mut mismatch = before["routine"]["arguments"].clone();
    mismatch["upstreamMaintenance"]["policyRevision"] = json!(
        mismatch["upstreamMaintenance"]["policyRevision"]
            .as_i64()
            .unwrap()
            + 1
    );
    sqlx::query("UPDATE intelligence_routines SET arguments=$2 WHERE id=$1")
        .bind(routine)
        .bind(&mismatch)
        .execute(&state.pool)
        .await?;
    assert!(
        crate::intelligence::execute(state, native, "context", json!({}))
            .await
            .is_err(),
        "mismatched persisted marker cannot obtain maintenance projection"
    );
    sqlx::query("UPDATE intelligence_routines SET arguments=$2 WHERE id=$1")
        .bind(routine)
        .bind(&before["routine"]["arguments"])
        .execute(&state.pool)
        .await?;
    let foreign = ExecutionContext {
        conversation_id: Some(Uuid::new_v4()),
        ..native.clone()
    };
    assert!(
        crate::intelligence::execute(state, &foreign, "context", json!({}))
            .await
            .is_err(),
        "foreign conversation cannot obtain maintenance projection"
    );
    sqlx::query("UPDATE intelligence_routines SET paused=true WHERE id=$1")
        .bind(routine)
        .execute(&state.pool)
        .await?;
    assert!(
        crate::intelligence::execute(state, native, "context", json!({}))
            .await
            .is_err(),
        "paused maintenance cannot obtain projection"
    );
    sqlx::query("UPDATE intelligence_routines SET paused=false WHERE id=$1")
        .bind(routine)
        .execute(&state.pool)
        .await?;
    assert_eq!(snapshot(routine, grant).await?, before);
    // A human-owned second routine can use this grant without authorizing a different
    // maintenance prompt. It must not inherit projection from the unchanged marker.
    let mut altered = before["routine"]["arguments"].clone();
    altered["prompt"] = json!("A different unapproved maintenance objective");
    let other = routines::execute(
        state,
        ordinary,
        "routine.create",
        json!({"grantId":grant,
        "targetId":target,"action":"agent.invoke","timezone":"UTC","localTime":"00:00",
        "weekdays":[1,2,3,4,5,6,7],"arguments":altered,"maxTokens":100,"maxAttempts":1,
        "operationId":format!("unapproved-maintenance-{}",Uuid::new_v4())}),
    )
    .await?;
    let other = c::id(&other, "id")?;
    sqlx::query(
        "UPDATE intelligence_routines SET next_due_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(other)
    .execute(&state.pool)
    .await?;
    let (status, _) = request(
        state,
        "routine.claim",
        json!({"limit":20,"leaseSeconds":120,"allowModel":true}),
        "routine.claim",
        false,
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "matching marker cannot authorize changed original arguments"
    );
    routines::execute(
        state,
        ordinary,
        "routine.pause",
        json!({"id":other,"paused":true}),
    )
    .await?;
    Ok(())
}

async fn native_operation(
    state: &AppState,
    ctx: &ExecutionContext,
    capability: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let conversation = ctx.conversation_id.unwrap();
    let now = Utc::now().timestamp();
    let claims = json!({"iss":"adam","aud":"studio-tools","iat":now,"exp":now+60,
        "sub":format!("studio:{}:{conversation}",ctx.organization_id),"organization_id":ctx.organization_id,
        "conversation_id":conversation,"actor_id":ctx.actor_id,"session_id":"upstream-maintenance-fixture"});
    let token = crate::identity_fixture::proof(
        &claims,
        studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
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
                    json!({"capability":capability,"arguments":arguments}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "native {capability}: {status} {result}"
    );
    Ok(result)
}

async fn export_budget_fixture(
    state: &AppState,
    ctx: &ExecutionContext,
    claim: &Value,
) -> anyhow::Result<()> {
    use axum::{Json, extract::Path, routing::post};
    use std::sync::{Arc, Mutex};
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let received = requests.clone();
    let peer=axum::Router::new().route("/v1/projects/upstream-fixture/operations/{operation}",post(
        move |Path(operation):Path<String>,headers:axum::http::HeaderMap,Json(body):Json<Value>| {
            let received=received.clone();async move {
                assert_eq!(headers["authorization"],"Bearer synthetic-upstream-fixture");
                received.lock().unwrap().push(json!({"operation":operation,"body":body}));
                let thread=body["thread_id"].as_str().map(str::to_owned).unwrap_or_else(||body["task"].as_str().unwrap().strip_prefix("fixture-run-").unwrap().into());
                let run=format!("fixture-run-{thread}");
                Json(match operation.as_str() {
                    "submit_task"=>{
                        assert_eq!(body["repo"],"https://example.invalid/approved-adam.git");
                        assert_eq!(body["upstream_maintenance"]["upstreams"]["vercel/ai"],"a".repeat(40));
                        json!({"id":run})
                    },
                    "summary"=>json!({"status":"running","run":{"run_id":run,"project_id":"upstream-fixture","tenant_id":"upstream-fixture","thread_id":thread,"brief_id":thread}}),
                    "inspect"=>json!({"task":{"id":run},"questions":[],"workers":[],"steps":[]}),
                    "pending_questions"=>json!([]),
                    _=>panic!("unexpected fixture backend effect {operation}")
                })
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    let keys = [
        "STUDIO_HORDE_URL",
        "STUDIO_HARNESS_URL",
        "STUDIO_BACKEND_CREDENTIALS_JSON",
    ];
    let previous = keys.map(|key| (key, std::env::var_os(key)));
    unsafe {
        std::env::set_var(keys[0], &origin);
        std::env::set_var(keys[1], &origin);
        std::env::set_var(keys[2],json!({"upstream-fixture":{"organizationId":ctx.organization_id,"tenantId":"upstream-fixture","hordeToken":"synthetic-upstream-fixture","repo":"https://example.invalid/approved-adam.git"}}).to_string());
    }
    let result = budget_fixture_journeys(state, ctx, claim, &requests).await;
    server.abort();
    for (key, value) in previous {
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
    result
}

async fn budget_fixture_journeys(
    state: &AppState,
    ctx: &ExecutionContext,
    claim: &Value,
    requests: &std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
) -> anyhow::Result<()> {
    let project = ctx.resource_id.unwrap();
    let query = json!({"kind":"threads"});
    let inventory = native_operation(state, ctx, "workspace.context", query.clone()).await?;
    assert_eq!(
        inventory,
        json!([]),
        "this exact project's initial owning inventory is empty"
    );
    let create = json!({"operationId":"maintenance-native-create","idea":format!("Maintain Adam through approved upstream parity work. {}",claim["context"]["maintenance"]["instructions"].as_str().unwrap()),
        "threadKind":"work","projectId":project,"parentThreadIds":[]});
    let created = native_operation(state, ctx, "workspace.create_thread", create.clone()).await?;
    let child = c::id(&created, "id")?;
    assert_eq!(created["projectId"], project.to_string());
    let observed = native_operation(
        state,
        ctx,
        "workspace.context",
        json!({"kind":"thread_delivery","id":child}),
    )
    .await?;
    assert_eq!(created["version"], observed["version"]);
    let current = crate::workspace::project_thread(state, ctx.actor_id, child).await?;
    assert_eq!(created["version"], current["version"]);
    assert!(created["lifecycle"]["reviews"].is_array());
    assert_eq!(created["lifecycle"], current["lifecycle"]);
    assert_eq!(created["records"], current["records"]);
    assert_eq!(
        created["executionArtifactVersions"],
        current["executionArtifactVersions"]
    );
    let build = json!({"threadId":child,"operationId":"maintenance-native-build","expectedVersion":created["version"]});
    let attempted = json!({"threadId":child,"operationId":build["operationId"],"expectedVersion":build["expectedVersion"],"action":"build","payload":{}});
    assert!(
        native_operation(state, ctx, "workspace.command", attempted.clone())
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM commands WHERE operation_id='maintenance-native-build'"
        )
        .fetch_one(&state.pool)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM backend_runs WHERE thread_id=$1")
            .bind(child)
            .fetch_one(&state.pool)
            .await?,
        0
    );
    // Seed an existing completed submission, rather than creating new work through the retired path.
    let binding = crate::intelligence::upstream_maintenance::for_command(state, ctx, "build")
        .await?
        .unwrap();
    let run = format!("fixture-run-{child}");
    let request = json!({"threadId":child,"action":"build","payload":{},"expectedVersion":build["expectedVersion"],"upstreamMaintenance":binding});
    let hash = hex::encode(sha2::Sha256::digest(serde_json::to_vec(&request)?));
    sqlx::query("INSERT INTO commands(org_id,actor_id,operation_id,kind,payload_hash,request,result,state) VALUES($1,$2,'maintenance-native-build','external:build',$3,$4,$5,'complete')")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(hash).bind(request).bind(json!({"runId":run})).execute(&state.pool).await?;
    sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation,evidence) VALUES($1,$2,$3,$4,'historical-submission',$5)")
        .bind(child).bind(ctx.organization_id).bind(project).bind(&run).bind(json!({"submission":{"id":run},"artifactVersions":[],"upstreamMaintenance":binding})).execute(&state.pool).await?;
    let built = native_operation(state, ctx, "workspace.command", attempted).await?;
    assert_eq!(built["runId"], run);
    let backend_operation = "historical-backend-build";
    let original_payload = json!({});
    assert!(matches!(
        crate::integrations::delivery::dispatch(
            state,
            ctx.actor_id,
            &created,
            "build",
            &original_payload,
            backend_operation
        )
        .await,
        Err(AppError::Invalid(_))
    ));
    let request_hash = hex::encode(sha2::Sha256::digest(serde_json::to_vec(&(
        child,
        "build",
        &original_payload,
    ))?));
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'build',$5,$6,'unknown')")
        .bind(ctx.organization_id).bind(child).bind(ctx.actor_id).bind(backend_operation).bind(request_hash).bind(&original_payload).execute(&state.pool).await?;
    let before:Value=sqlx::query_scalar("SELECT to_jsonb(o) FROM backend_operations o WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(backend_operation).fetch_one(&state.pool).await?;
    assert!(matches!(
        crate::integrations::delivery::dispatch(
            state,
            ctx.actor_id,
            &created,
            "build",
            &original_payload,
            backend_operation
        )
        .await,
        Err(AppError::Unavailable(_))
    ));
    let after:Value=sqlx::query_scalar("SELECT to_jsonb(o) FROM backend_operations o WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(backend_operation).fetch_one(&state.pool).await?;
    assert_eq!(
        before, after,
        "an unknown Build remains untouched and is not resubmitted"
    );
    let saved_result = json!({"runId":run,"phase":"building"});
    sqlx::query("UPDATE backend_operations SET state='complete',result=$4 WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(ctx.organization_id).bind(ctx.actor_id).bind(backend_operation).bind(&saved_result).execute(&state.pool).await?;
    assert_eq!(
        crate::integrations::delivery::dispatch(
            state,
            ctx.actor_id,
            &created,
            "build",
            &original_payload,
            backend_operation
        )
        .await?,
        saved_result
    );
    assert!(matches!(
        crate::integrations::delivery::dispatch(
            state,
            ctx.actor_id,
            &created,
            "build",
            &json!({"changed":true}),
            backend_operation
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let reconciled = native_operation(
        state,
        ctx,
        "workspace.context",
        json!({"kind":"thread_delivery","id":child}),
    )
    .await?;
    assert_eq!(reconciled["runId"], built["runId"]);
    let report = json!({"invocationId":claim["invocationId"],"operationId":"maintenance-native-report",
        "summary":format!("Upstream maintenance supervision: existing Run {} is still running. New submissions are held for accepted-scope native delegation. Source thread {} at current version {} remains readable; no new Build was admitted. Existing finite grant, budgets and PR-only gates remain unchanged.",built["runId"].as_str().unwrap(),child,built["version"]),
        "sourceRefs":[{"resourceId":child,"version":built["version"]}],"receiptRefs":[]});
    let reported = native_operation(state, ctx, "invocation.finish", report.clone()).await?;
    assert_eq!(reported["state"], "completion_pending");
    let resumed = native_operation(state, ctx, "invocation.finish", report.clone()).await?;
    assert_eq!(
        resumed, reported,
        "uncertain report retry keeps the exact request"
    );
    let row = sqlx::query("SELECT state,work_ref FROM intelligence_invocations WHERE id=$1")
        .bind(c::id(claim, "invocationId")?)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(row.get::<String, _>("state"), "running");
    let saved = row.get::<Value, _>("work_ref")["completionRequest"].clone();
    for key in ["summary", "sourceRefs", "receiptRefs", "operationId"] {
        assert_eq!(saved[key], report[key]);
    }
    let scope = json!({"organizationId":ctx.organization_id,"actorId":ctx.actor_id,"conversationId":ctx.conversation_id,"sessionId":"upstream-maintenance-fixture","rootSessionId":"upstream-maintenance-fixture"});
    let policy = ok(state, "budget.policy", json!({"scope":scope})).await?;
    assert_eq!(policy["kind"], "bounded_calls");
    assert_eq!(policy["maxInputBytes"], 262144);
    let call = Uuid::new_v4();
    let reserved=ok(state,"budget.reserve",json!({"scope":scope,"callId":call,"requestHash":"f".repeat(64),"provider":"eve-mock","modelId":"synthetic-internal-control","inputBytes":1,"requestedOutputTokens":1})).await?;
    assert_eq!(reserved["callId"], call.to_string());
    let settled=ok(state,"budget.settle",json!({"scope":scope,"callId":call,"inputBytes":1,"outputBytes":0,"inputTokens":1,"outputTokens":0})).await?;
    assert_eq!(
        settled["bytesSettled"], true,
        "projection cannot remove internal budget lifecycle"
    );
    let projected = native_operation(state, ctx, "context", json!({})).await?;
    let guidance = native_operation(state, ctx, "guidance.package", json!({})).await?;
    assert_eq!(guidance["instructionsOnly"], true);
    let bootstrap = crate::intelligence::upstream_maintenance::supervisor::bootstrap(state, ctx)
        .await?
        .unwrap();
    assert_eq!(bootstrap["work"].as_array().unwrap().len(), 1);
    assert_eq!(bootstrap["work"][0]["runId"], built["runId"]);
    supervisor_smoke::unknown_without_run(state, ctx, claim, child, &built).await?;
    let sends = requests.lock().unwrap();
    assert_eq!(
        sends
            .iter()
            .filter(|v| v["operation"] == "submit_task")
            .count(),
        0,
        "new submissions are retired and historical reconciliation cannot submit work"
    );
    let mut context = claim["context"].clone();
    context["maintenance"] = bootstrap;
    let fixture = json!({"schemaVersion":1,"projectedContext":projected,"ordinaryContext":ctx,"claimContext":claim["context"],"prompt":claim["prompt"],"policy":policy,"guidancePackage":guidance,
        "journeys":[{"kind":"held","rounds":[{"toolCalls":[{"name":"system_context","input":{"kind":"thread_delivery","id":child},"result":reconciled}]},{"toolCalls":[{"name":"system_invocation_finish","input":report,"result":reported}]}],"finalText":"New work is held for accepted-scope native delegation. Existing Run remains running; publication is unverified."},
        {"kind":"reconcile","claimContext":context,"rounds":[{"toolCalls":[{"name":"system_context","input":{"kind":"thread_delivery","id":child},"result":reconciled}]},{"toolCalls":[{"name":"system_invocation_finish","input":report,"result":resumed}]}],"finalText":"Existing Run reconciled without a new submission."}]});
    if let Some(path) = std::env::var_os("SYSTEM_MAINTENANCE_BOOTSTRAP_FIXTURE") {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(&serde_json::to_vec_pretty(&fixture)?)?;
        file.sync_all()?;
    }
    Ok(())
}
