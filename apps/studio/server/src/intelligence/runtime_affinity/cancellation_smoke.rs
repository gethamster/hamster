//! Existing real PostgreSQL/signed-owner fixture; deadlines expire without rewriting them.
use super::*;

struct Work {
    id: Uuid,
    routine: Uuid,
    ack: Value,
    mode: &'static str,
    deadline: chrono::DateTime<Utc>,
}

async fn fixture(
    state: &AppState,
    context: &ExecutionContext,
    owner: &Profile,
    target: Uuid,
    mode: &'static str,
) -> anyhow::Result<Work> {
    let routine = crate::intelligence::routines::execute(
        state,
        context,
        "routine.create",
        json!({
            "grantId":context.automation_grant_id,"targetId":target,"action":"agent.invoke",
            "timezone":"UTC","localTime":"00:00","weekdays":[1,2,3,4,5,6,7],
            "arguments":{"prompt":"Bounded expiry regression"},"maxTokens":100,"maxAttempts":1,
            "operationId":format!("cancel-expiry-routine-{mode}")
        }),
    )
    .await?;
    let rid = c::id(&routine, "id")?;
    let deadline = Utc::now() + chrono::Duration::seconds(3);
    let key = format!("expiry-fixture-{mode}");
    let invocation = c::execute(state, context, "invocation.create", json!({
        "grantId":context.automation_grant_id,"targetId":target,"targetVersion":1,"action":"agent.invoke",
        "operationId":format!("cancel-expiry-invocation-{mode}"),"arguments":{"prompt":"Bounded expiry regression"},
        "workRef":{"routineId":rid,"occurrenceKey":key},"maxTokens":100,"maxAttempts":1,"deadline":deadline
    })).await?;
    let id = c::id(&invocation, "id")?;
    let claims = ok(
        state,
        "invocation.claim",
        json!({"limit":20,"leaseSeconds":120,"allowModel":true}),
        Some(owner),
    )
    .await?;
    let claim = claims["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["invocationId"] == invocation["id"])
        .unwrap();
    let ack = json!({"invocationId":id,"conversationId":claim["conversationId"],"sessionId":format!("native-expiry-{mode}")});
    let binding = json!({"invocationId":id,"conversationId":claim["conversationId"],"leaseId":claim["leaseId"],"sessionId":ack["sessionId"]});
    ok(state, "invocation.dispatched", binding, Some(owner)).await?;
    // Only this fixture association is inserted directly. Admission, immutable short deadline,
    // native binding and cancellation use their production APIs; no clock/deadline is changed.
    sqlx::query("INSERT INTO intelligence_routine_occurrences(routine_id,occurrence_key,claim_operation_id,due_at,invocation_id,lease_id,lease_owner,lease_until,conversation_id,session_id,result) SELECT $2,$3,$4,created_at,id,lease_id,lease_owner,lease_until,(work_ref->>'conversationId')::uuid,work_ref->>'sessionId',jsonb_build_object('dispatchAccepted',true) FROM intelligence_invocations WHERE id=$1")
        .bind(id).bind(rid).bind(&key).bind(format!("cancel-expiry-claim-{mode}")).execute(&state.pool).await?;
    sqlx::query("INSERT INTO intelligence_model_calls(id,invocation_id,session_id,request_hash,provider,model_id,input_bytes,input_reserved,output_reserved,state,input_actual,output_actual,settled_at,output_bytes_reserved,output_bytes_actual,bytes_settled_at) VALUES($1,$2,$3,$4,'fixture','fixture-model',123,50,20,'settled',11,7,now(),1024,41,now())")
        .bind(Uuid::new_v4()).bind(id).bind(ack["sessionId"].as_str().unwrap()).bind("a".repeat(64)).execute(&state.pool).await?;
    Ok(Work {
        id,
        routine: rid,
        ack,
        mode,
        deadline,
    })
}

async fn frozen(state: &AppState, work: &Work) -> anyhow::Result<Value> {
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('invocation',to_jsonb(i)-ARRAY['state','lease_id','lease_until','updated_at','work_ref','result'],'workRef',i.work_ref-'cancelConfirmed','grant',to_jsonb(g),'routine',to_jsonb(r),'occurrence',to_jsonb(o)-ARRAY['state','result','lease_until'],'calls',(SELECT jsonb_agg(to_jsonb(m) ORDER BY m.id) FROM intelligence_model_calls m WHERE m.invocation_id=i.id)) FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id JOIN intelligence_routine_occurrences o ON o.invocation_id=i.id JOIN intelligence_routines r ON r.id=o.routine_id WHERE i.id=$1")
        .bind(work.id).fetch_one(&state.pool).await?)
}

async fn verdict(state: &AppState, work: &Work) -> anyhow::Result<Value> {
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('invocation',i.state,'occurrence',o.state,'result',i.result,'occurrenceResult',o.result,'invocationLease',i.lease_id,'invocationLeaseUntil',i.lease_until,'occurrenceLeaseUntil',o.lease_until,'confirmed',i.work_ref->'cancelConfirmed') FROM intelligence_invocations i JOIN intelligence_routine_occurrences o ON o.invocation_id=i.id WHERE i.id=$1")
        .bind(work.id).fetch_one(&state.pool).await?)
}

pub(super) async fn exercise(
    state: &AppState,
    human: &ExecutionContext,
    origin: &ExecutionContext,
    owner: &Profile,
    foreign: &Profile,
    target: Uuid,
) -> anyhow::Result<()> {
    let grant = c::execute(state, human, "automation.grant.create", json!({
        "targetId":target,"action":"agent.invoke","operationId":"expiry-settlement-grant",
        "expiresAt":Utc::now()+chrono::Duration::days(1),"maxInvocations":8,"tokenBudget":10000,
        "maxAttempts":1,"budgetKind":"bounded_calls","maxModelCalls":20,"maxInputBytes":262144,"maxOutputBytes":65536
    })).await?;
    let context = ExecutionContext {
        automation_grant_id: Some(c::id(&grant, "id")?),
        ..origin.clone()
    };
    let mut work = Vec::new();
    for mode in [
        "fresh",
        "persisted",
        "complete",
        "failed",
        "cancelled",
        "unconfirmed",
    ] {
        let item = fixture(state, &context, owner, target, mode).await?;
        if mode == "fresh" {
            assert_eq!(
                request(state, "invocation.cancelled", item.ack.clone(), Some(owner))
                    .await?
                    .0,
                StatusCode::FORBIDDEN,
                "active authority rejects cancellation acknowledgement"
            );
        }
        work.push(item);
    }
    let wait = (work.last().unwrap().deadline - Utc::now())
        .to_std()
        .unwrap_or_default();
    tokio::time::sleep(wait + std::time::Duration::from_millis(50)).await;
    for item in &work {
        if ["complete", "failed", "cancelled"].contains(&item.mode) {
            sqlx::query("UPDATE intelligence_invocations SET state=$2,result=jsonb_build_object('canonical',$2::text) WHERE id=$1")
                .bind(item.id).bind(item.mode).execute(&state.pool).await?;
        }
    }
    let first = &work[0];
    for (field, replacement) in [
        ("sessionId", json!("foreign-session")),
        ("conversationId", json!(Uuid::new_v4())),
    ] {
        let bad = Value::Object(
            first
                .ack
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        if key == field {
                            replacement.clone()
                        } else {
                            value.clone()
                        },
                    )
                })
                .collect(),
        );
        assert_eq!(
            request(state, "invocation.cancelled", bad, Some(owner))
                .await?
                .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            state,
            "invocation.cancelled",
            first.ack.clone(),
            Some(foreign)
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    for item in work
        .iter()
        .filter(|item| item.mode != "persisted" && item.mode != "unconfirmed")
    {
        let before = frozen(state, item).await?;
        let acknowledged = ok(state, "invocation.cancelled", item.ack.clone(), Some(owner)).await?;
        let expected = if item.mode == "fresh" {
            "failed"
        } else {
            item.mode
        };
        let after = verdict(state, item).await?;
        assert_eq!(
            after["invocation"], expected,
            "expired owning native acknowledgement must settle abstract state"
        );
        assert_eq!(after["occurrence"], expected);
        assert_eq!(after["result"], after["occurrenceResult"]);
        if item.mode == "fresh" {
            assert_eq!(after["result"]["reason"], "supervision_deadline_expired");
            assert_eq!(after["result"]["scope"], "supervision");
            assert_eq!(after["result"]["nativeCancellationConfirmed"], true);
        } else {
            assert_eq!(after["result"], json!({"canonical":item.mode}));
        }
        for lease in [
            "invocationLease",
            "invocationLeaseUntil",
            "occurrenceLeaseUntil",
        ] {
            assert!(after[lease].is_null());
        }
        assert_eq!(after["confirmed"], true);
        assert_eq!(
            ok(state, "invocation.cancelled", item.ack.clone(), Some(owner)).await?,
            acknowledged
        );
        assert_eq!(
            frozen(state, item).await?,
            before,
            "authority, usage, IDs and immutable work must survive settlement"
        );
    }
    let interrupted = &work[1];
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref||'{\"cancelConfirmed\":true}'::jsonb WHERE id=$1").bind(interrupted.id).execute(&state.pool).await?;
    let before = frozen(state, interrupted).await?;
    ok(
        state,
        "routine.claim",
        json!({"limit":20,"allowModel":false}),
        Some(foreign),
    )
    .await?;
    assert_eq!(verdict(state, interrupted).await?["invocation"], "running");
    for _ in 0..2 {
        let response = ok(
            state,
            "routine.claim",
            json!({"limit":20,"allowModel":false}),
            Some(owner),
        )
        .await?;
        assert!(
            response["claims"]
                .as_array()
                .unwrap()
                .iter()
                .all(|claim| claim["invocationId"] != interrupted.id.to_string())
        );
    }
    assert_eq!(
        verdict(state, interrupted).await?["invocation"],
        "failed",
        "persisted owning acknowledgement must reconcile without a new native cancellation"
    );
    assert_eq!(verdict(state, interrupted).await?["occurrence"], "failed");
    assert_eq!(frozen(state, interrupted).await?, before);
    assert_eq!(
        verdict(state, &work[5]).await?["invocation"],
        "running",
        "an unconfirmed expired dispatch cannot be guessed terminal"
    );
    // Simulate only the test routine's next natural due instant; no expired work is resumed.
    sqlx::query(
        "UPDATE intelligence_routines SET next_due_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(interrupted.routine)
    .execute(&state.pool)
    .await?;
    let next = ok(
        state,
        "routine.claim",
        json!({"limit":20,"allowModel":true}),
        Some(owner),
    )
    .await?;
    assert!(
        next["claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |claim| claim["routineId"] == interrupted.routine.to_string()
                    && claim["invocationId"] != interrupted.id.to_string()
            )
    );
    Ok(())
}
