//! Signed owner routing in the existing isolated PostgreSQL fixture; zero SDK/provider effects.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use chrono::Utc;
use tower::ServiceExt;
async fn request(
    state: &AppState,
    cap: &str,
    args: Value,
    owner: Option<&Profile>,
) -> anyhow::Result<(StatusCode, Value)> {
    let now = Utc::now().timestamp();
    let mut claims = json!({"iss":"system-agent","aud":"foundry-broker","sub":"system-agent-channel-broker","iat":now,"exp":now+60,"capability":cap});
    if let Some(p) = owner {
        claims["runtime_url"] = json!(p.runtime_url);
        claims["application_id"] = json!(p.application_id);
        claims["application_revision"] = json!(p.application_revision);
    }
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(
            std::env::var("FOUNDRY_ADAM_SERVICE_SECRET")?.as_bytes(),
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
                .body(Body::from(
                    json!({"capability":cap,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let data = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    Ok((status, data))
}
async fn ok(
    state: &AppState,
    cap: &str,
    args: Value,
    owner: Option<&Profile>,
) -> anyhow::Result<Value> {
    let (status, data) = request(state, cap, args, owner).await?;
    anyhow::ensure!(status == StatusCode::OK, "{cap}: {status} {data}");
    Ok(data)
}
fn configure(org: Uuid, p: &Profile) {
    unsafe {
        std::env::set_var("FOUNDRY_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":p.tenant_id,"projectId":p.project_id,"runtimeUrl":p.runtime_url,"applicationId":p.application_id,"revision":p.application_revision}}).to_string());
    }
}
pub(crate) async fn exercise(state: &AppState, org: Uuid, actor: Uuid) -> anyhow::Result<()> {
    let a = Profile {
        runtime_url: "http://127.0.0.1:18101/".into(),
        application_id: "system-agent".into(),
        application_revision: "retained-owner-a".into(),
        tenant_id: "affinity-a".into(),
        project_id: "chief-a".into(),
    };
    let b = Profile {
        runtime_url: "http://127.0.0.1:18102/".into(),
        application_id: "system-agent".into(),
        application_revision: "new-owner-b".into(),
        tenant_id: "affinity-b".into(),
        project_id: "chief-b".into(),
    };
    configure(org, &a);
    let target = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)",
    )
    .bind(target)
    .bind(org)
    .bind(actor)
    .execute(&state.pool)
    .await?;
    let context = crate::intelligence::browser_context(state, actor, org, Some(target)).await?;
    let direct_grant=c::execute(state,&context,"automation.grant.create",json!({"targetId":target,"action":"work.feedback","operationId":"affinity-direct-grant","expiresAt":Utc::now()+chrono::Duration::days(2),"maxInvocations":1,"tokenBudget":100,"maxAttempts":1})).await?;
    let direct=c::execute(state,&context,"invocation.create",json!({"grantId":direct_grant["id"],"targetId":target,"targetVersion":1,"action":"work.feedback","operationId":"affinity-direct","arguments":{},"workRef":{},"maxTokens":1,"maxAttempts":1,"deadline":Utc::now()+chrono::Duration::hours(1)})).await?;
    let direct_status = ok(
        state,
        "invocation.status",
        json!({"invocationId":direct["id"]}),
        None,
    )
    .await?;
    assert!(
        direct_status.get("runtimeOwner").is_none(),
        "Ownerless non-native actions keep their original status contract"
    );
    sqlx::query("UPDATE intelligence_invocations SET state='complete' WHERE id=$1")
        .bind(c::id(&direct, "id")?)
        .execute(&state.pool)
        .await?;

    let origin = crate::integrations::conversations::ensure_isolated(
        state,
        actor,
        org,
        Some(target),
        None,
        "affinity-origin-a",
    )
    .await?;
    let ctx_a = ExecutionContext {
        conversation_id: Some(origin),
        ..context.clone()
    };
    let grant=c::execute(state,&ctx_a,"automation.grant.create",json!({"targetId":target,"action":"agent.invoke","operationId":"affinity-grant","expiresAt":Utc::now()+chrono::Duration::days(2),"maxInvocations":8,"tokenBudget":10000,"maxAttempts":1})).await?;
    let ctx_a = ExecutionContext {
        automation_grant_id: Some(c::id(&grant, "id")?),
        ..ctx_a
    };
    let input = json!({"grantId":grant["id"],"targetId":target,"targetVersion":1,"action":"agent.invoke","operationId":"affinity-original-a","arguments":{"task":"Read only fixture work"},"workRef":{},"maxTokens":100,"maxAttempts":1,"deadline":Utc::now()+chrono::Duration::hours(1)});
    let first = c::execute(state, &ctx_a, "invocation.create", input.clone()).await?;
    let first_id = c::id(&first, "id")?;
    assert_eq!(
        sqlx::query_scalar::<_, Value>(
            "SELECT runtime_owner FROM intelligence_invocations WHERE id=$1"
        )
        .bind(first_id)
        .fetch_one(&state.pool)
        .await?,
        json!(a)
    );
    let routine=crate::intelligence::routines::execute(state,&ctx_a,"routine.create",json!({"grantId":grant["id"],"targetId":target,"action":"agent.invoke","timezone":"UTC","localTime":"00:00","weekdays":[1,2,3,4,5,6,7],"arguments":{"task":"Bounded fixture cadence"},"maxTokens":100,"maxAttempts":1,"operationId":"affinity-routine-a"})).await?;
    let routine_id = c::id(&routine, "id")?;
    sqlx::query(
        "UPDATE intelligence_routines SET next_due_at=now()-interval '1 minute' WHERE id=$1",
    )
    .bind(routine_id)
    .execute(&state.pool)
    .await?;
    configure(org, &b);
    assert_eq!(
        c::execute(state, &ctx_a, "invocation.create", input).await?["id"],
        first["id"]
    );
    assert_eq!(
        sqlx::query_scalar::<_, i32>(
            "SELECT invocations_reserved FROM intelligence_automation_grants WHERE id=$1"
        )
        .bind(c::id(&grant, "id")?)
        .fetch_one(&state.pool)
        .await?,
        1
    );
    let mut second_input = json!({"grantId":grant["id"],"targetId":target,"targetVersion":1,"action":"agent.invoke","operationId":"affinity-new-b","arguments":{"task":"Independent new fixture work"},"workRef":{},"maxTokens":100,"maxAttempts":1,"deadline":Utc::now()+chrono::Duration::hours(1)});
    let second = c::execute(state, &context, "invocation.create", second_input.clone()).await?;
    assert_eq!(
        sqlx::query_scalar::<_, Value>(
            "SELECT runtime_owner FROM intelligence_invocations WHERE id=$1"
        )
        .bind(c::id(&second, "id")?)
        .fetch_one(&state.pool)
        .await?,
        json!(b)
    );
    let b_claims = ok(
        state,
        "invocation.claim",
        json!({"limit":1,"allowModel":true,"_runtimeOwner":a.owner()?}),
        Some(&b),
    )
    .await?;
    assert_eq!(b_claims["claims"].as_array().unwrap().len(), 1);
    assert_eq!(b_claims["claims"][0]["invocationId"], second["id"]);
    assert_eq!(b_claims["claims"][0]["runtimeOwner"], json!(b.owner()?));
    assert_eq!(
        request(
            state,
            "invocation.status",
            json!({"invocationId":first_id}),
            Some(&b)
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT attempts FROM intelligence_invocations WHERE id=$1")
            .bind(first_id)
            .fetch_one(&state.pool)
            .await?,
        0
    );
    assert_eq!(
        ok(
            state,
            "routine.claim",
            json!({"limit":10,"allowModel":true}),
            Some(&b)
        )
        .await?["claims"],
        json!([])
    );
    let a_claims = ok(
        state,
        "invocation.claim",
        json!({"limit":10,"allowModel":true}),
        Some(&a),
    )
    .await?;
    let claim = a_claims["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["invocationId"] == first["id"])
        .unwrap();
    assert_eq!(claim["runtimeOwner"], json!(a.owner()?));
    assert_eq!(
        claim["auth"]["attributes"]["foundry_tenant_id"],
        a.tenant_id
    );
    let binding = json!({"invocationId":first_id,"leaseId":claim["leaseId"],"conversationId":claim["conversationId"],"sessionId":"affinity-original-native-a"});
    assert_eq!(
        request(state, "invocation.bind", binding.clone(), Some(&b))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    ok(state, "invocation.bind", binding.clone(), Some(&a)).await?;
    let stored:Value=sqlx::query_scalar("SELECT jsonb_build_object('url',runtime_url,'revision',application_revision,'namespace',execution_tenant) FROM agent_conversations WHERE id=$1").bind(c::id(claim,"conversationId")?).fetch_one(&state.pool).await?;
    assert_eq!(
        stored,
        json!({"url":a.runtime_url,"revision":a.application_revision,"namespace":a.tenant_id})
    );
    let due = ok(
        state,
        "routine.claim",
        json!({"limit":10,"allowModel":true}),
        Some(&a),
    )
    .await?;
    let occurrence = due["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["routineId"] == routine["id"])
        .unwrap();
    assert_eq!(occurrence["runtimeOwner"], json!(a.owner()?));
    assert_eq!(
        sqlx::query_scalar::<_, Value>(
            "SELECT runtime_owner FROM intelligence_invocations WHERE id=$1"
        )
        .bind(c::id(occurrence, "invocationId")?)
        .fetch_one(&state.pool)
        .await?,
        json!(a)
    );
    // NULL legacy ownership is inferred only from the actual original conversation, even under default B.
    sqlx::query("UPDATE intelligence_invocations SET runtime_owner=NULL WHERE id=$1")
        .bind(first_id)
        .execute(&state.pool)
        .await?;
    assert_eq!(
        ok(
            state,
            "invocation.status",
            json!({"invocationId":first_id}),
            Some(&a)
        )
        .await?["active"],
        true
    );
    assert_eq!(
        request(
            state,
            "invocation.status",
            json!({"invocationId":first_id}),
            Some(&b)
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    // Revocation cancels only the owning listener's work; foreign acknowledgement cannot alter it.
    c::execute(
        state,
        &context,
        "automation.grant.revoke",
        json!({"id":grant["id"]}),
    )
    .await?;
    let foreign = ok(state, "invocation.cancellations", json!({}), Some(&b)).await?;
    assert!(
        !foreign["cancellations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["invocationId"] == first["id"])
    );
    let own = ok(state, "invocation.cancellations", json!({}), Some(&a)).await?;
    assert!(
        own["cancellations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["invocationId"] == first["id"]
                && v["runtimeOwner"] == json!(a.owner().unwrap()))
    );
    assert_eq!(
        request(state, "invocation.cancelled", binding.clone(), Some(&b))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    assert!(
        sqlx::query_scalar::<_, Value>("SELECT work_ref FROM intelligence_invocations WHERE id=$1")
            .bind(first_id)
            .fetch_one(&state.pool)
            .await?["cancelConfirmed"]
            .is_null()
    );
    // A pre-affinity orphan never gets guessed onto current B; only explicit legacy operator config admits it.
    let legacy_grant=c::execute(state,&context,"automation.grant.create",json!({"targetId":target,"action":"agent.invoke","operationId":"affinity-legacy-grant","expiresAt":Utc::now()+chrono::Duration::days(2),"maxInvocations":2,"tokenBudget":1000,"maxAttempts":1})).await?;
    second_input["grantId"] = legacy_grant["id"].clone();
    second_input["operationId"] = json!("affinity-orphan");
    let orphan = c::execute(state, &context, "invocation.create", second_input).await?;
    sqlx::query("UPDATE intelligence_invocations SET runtime_owner=NULL WHERE id=$1")
        .bind(c::id(&orphan, "id")?)
        .execute(&state.pool)
        .await?;
    unsafe {
        std::env::remove_var("FOUNDRY_RETAINED_ORGANIZATION_EXECUTION_JSON");
    }
    assert_eq!(
        ok(
            state,
            "invocation.claim",
            json!({"limit":10,"allowModel":true}),
            None
        )
        .await?["claims"],
        json!([])
    );
    assert_eq!(
        ok(
            state,
            "invocation.claim",
            json!({"limit":10,"allowModel":true}),
            Some(&b)
        )
        .await?["claims"],
        json!([])
    );
    unsafe {
        std::env::set_var(
            "FOUNDRY_RETAINED_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string():a}).to_string(),
        );
    }
    let legacy = ok(
        state,
        "invocation.claim",
        json!({"limit":10,"allowModel":true}),
        None,
    )
    .await?;
    assert!(legacy["claims"].as_array().unwrap().iter().any(
        |v| v["invocationId"] == orphan["id"] && v["runtimeOwner"] == json!(a.owner().unwrap())
    ));
    Ok(())
}

/// Exercise an original valid lease with a foreign signed runtime and omitted caller scope.
pub(crate) async fn refuse_foreign_ingress(
    state: &AppState,
    binding: &Value,
    completion: &Value,
) -> anyhow::Result<()> {
    let conversation = c::id(binding, "conversationId")?;
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?;
    let mut tx = state.pool.begin().await?;
    let mut foreign = conversation_in_tx(&mut tx, org, conversation).await?;
    tx.commit().await?;
    foreign.application_revision.push_str("-foreign");
    let before:Value=sqlx::query_scalar("SELECT jsonb_build_object('state',state,'receipt',receipt,'leaseId',lease_id) FROM intelligence_events WHERE id=$1").bind(c::id(completion,"id")?).fetch_one(&state.pool).await?;
    let mut omitted = binding.clone();
    omitted.as_object_mut().unwrap().remove("conversationId");
    assert_eq!(
        request(state, "channel.bind", omitted, Some(&foreign))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(state, "event.complete", completion.clone(), Some(&foreign))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    let after:Value=sqlx::query_scalar("SELECT jsonb_build_object('state',state,'receipt',receipt,'leaseId',lease_id) FROM intelligence_events WHERE id=$1").bind(c::id(completion,"id")?).fetch_one(&state.pool).await?;
    assert_eq!(
        before, after,
        "Foreign owner cannot settle or rebind original ingress lease"
    );
    Ok(())
}
