//! Real owning PostgreSQL and HTTP boundaries; no model call or live repository write.
use super::*;
use crate::intelligence::guidance;
pub(super) async fn exercise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    target: Uuid,
) -> anyhow::Result<()> {
    let ctx = crate::intelligence::browser_context(state, actor, org, Some(target)).await?;
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(target)
        .fetch_one(&state.pool)
        .await?;
    let policy = format!("maintenance-{}", Uuid::new_v4());
    let marker = json!({"policyId":policy,"policyRevision":1,"upstreamRepositories":["vercel/ai","vercel/chat","vercel/eve"],
        "budget":{"reference":"worker-budget-fixture","max_model_calls":10,"max_input_bytes":262144,"max_output_bytes":65536}});
    let proposal = json!({"operationId":Uuid::new_v4(),"targetId":target,"targetVersion":version,"action":"agent.invoke","intent":"routine",
        "arguments":{"prompt":"Maintain Adam from the exact upstream ledger.","upstreamMaintenance":marker},
        "expiresAt":Utc::now()+chrono::Duration::days(2),"maxInvocations":3,"maxAttempts":1,"budgetKind":"bounded_calls",
        "maxModelCalls":5,"maxInputBytes":262144,"maxOutputBytes":65536,"timezone":"America/Los_Angeles","localTime":"23:00","weekdays":[1,2,3,4,5,6,7]});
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
    let sources = json!({"vercel/ai":"a".repeat(40),"vercel/chat":"b".repeat(40),"vercel/eve":"c".repeat(40)});
    let collected_until = Utc::now().timestamp();
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref || jsonb_build_object('upstreamMaintenanceSources',$2::jsonb,'upstreamMaintenanceCollectedUntil',$3::bigint) WHERE id=$1").bind(invocation).bind(&sources).bind(collected_until).execute(&state.pool).await?;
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
        std::env::set_var("FOUNDRY_MAINTENANCE_AUTHORITY_TOKEN", service_secret);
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
    c::execute(state, &ctx, "automation.grant.revoke", json!({"id":grant})).await?;
    assert_eq!(
        check(invocation, service_secret).await?.status(),
        StatusCode::FORBIDDEN
    );
    unsafe {
        std::env::remove_var("FOUNDRY_MAINTENANCE_AUTHORITY_TOKEN");
    }
    Ok(())
}
