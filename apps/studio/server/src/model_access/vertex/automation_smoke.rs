//! Native automation retains its owning invocation ledger and fails closed on provider overruns.
use super::*;

async fn select(state: &AppState, cfg: &Config, actor: Uuid, org: Uuid) -> AppResult<Uuid> {
    let connection = Uuid::new_v4();
    create(
        state,
        cfg,
        actor,
        org,
        &json!({"operationId":connection,"label":"Native automation"}),
    )
    .await?;
    // The companion HTTP fixture covers selection authorization and CSRF.
    sqlx::query("UPDATE model_connections SET is_default=false WHERE org_id=$1")
        .bind(org)
        .execute(&state.pool)
        .await?;
    sqlx::query("UPDATE model_connections SET is_default=true WHERE id=$1")
        .bind(connection)
        .execute(&state.pool)
        .await?;
    Ok(connection)
}

pub(super) async fn exercise(state: &AppState, cfg: &Config) -> anyhow::Result<()> {
    let (context, scope, invocation, _) =
        crate::intelligence::budgets::smoke::fixture(state, "bounded_calls").await?;
    let connection = select(state, cfg, context.actor_id, context.organization_id).await?;
    let policy = execute(state, cfg, "budget.policy", &json!({"scope":scope})).await?;
    assert_eq!(policy["invocationId"], json!(invocation));
    assert_eq!(policy["budgetId"], json!(invocation));
    assert_eq!(policy["connectionId"], json!(connection));
    let request = json!({"scope":scope,"provider":PROVIDER,"modelId":MODEL,"callId":Uuid::new_v4(),
        "requestHash":"b".repeat(64),"inputBytes":200,"requestedOutputTokens":80});
    let permit = execute(state, cfg, "budget.reserve", &request).await?;
    assert_eq!(permit["policy"], policy);
    assert_eq!(permit["outputTokens"], 80);
    let call = id(&permit, "callId")?;
    let row =
        sqlx::query("SELECT hosted_broker,input_bytes FROM intelligence_model_calls WHERE id=$1")
            .bind(call)
            .fetch_one(&state.pool)
            .await?;
    assert!(!row.get::<bool, _>("hosted_broker"));
    assert_eq!(row.get::<i64, _>("input_bytes"), 200);
    let settled = execute(
        state,
        cfg,
        "budget.settle",
        &json!({"scope":scope,"callId":call,
        "outputBytes":100,"inputTokens":40,"outputTokens":20}),
    )
    .await?;
    assert_eq!(settled["settled"], true);
    let row = sqlx::query("SELECT state,input_actual,output_actual,output_bytes_actual FROM intelligence_model_calls WHERE id=$1")
        .bind(call).fetch_one(&state.pool).await?;
    assert_eq!(row.get::<String, _>("state"), "settled");
    assert_eq!(row.get::<i64, _>("input_actual"), 40);
    assert_eq!(row.get::<i64, _>("output_actual"), 20);
    assert_eq!(row.get::<i64, _>("output_bytes_actual"), 100);
    let mut next = request.clone();
    next["callId"] = json!(Uuid::new_v4());
    let permit = execute(state, cfg, "budget.reserve", &next).await?;
    let overrun = execute(state, cfg, "budget.settle", &json!({"scope":scope,"callId":permit["callId"],
        "outputBytes":permit["outputBytes"].as_i64().unwrap()+1,"inputTokens":40,"outputTokens":20})).await?;
    assert_eq!(overrun["providerBudgetViolation"], true);
    assert_eq!(overrun["bytesSettled"], false);
    let status: String =
        sqlx::query_scalar("SELECT state FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(status, "failed");
    assert!(
        execute(state, cfg, "budget.policy", &json!({"scope":scope}))
            .await
            .is_err()
    );

    let (context, scope, _, _) =
        crate::intelligence::budgets::smoke::fixture(state, "strict_tokens").await?;
    select(state, cfg, context.actor_id, context.organization_id).await?;
    assert!(
        execute(state, cfg, "budget.policy", &json!({"scope":scope}))
            .await
            .is_err()
    );
    Ok(())
}
