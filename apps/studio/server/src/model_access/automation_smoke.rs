use super::*;
use sqlx::{
    PgPool, Row,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::str::FromStr;
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; creates and drops a schema"]
async fn postgres_hosted_automation_reuses_budget_authority() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("model_auto_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let opts = PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect_with(opts)
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let (state, _, _, _) = smoke::seed(pool.clone()).await?;
    let cfg = smoke::config();
    let (context, scope, invocation, grant) =
        crate::intelligence::budgets::smoke::fixture(&state, "bounded_calls").await?;
    let connection = Uuid::new_v4();
    connections::enroll(
        &state,
        &cfg,
        &smoke::enrollment(context.organization_id, connection, "platform"),
    )
    .await?;
    sqlx::query("UPDATE model_connections SET is_default=false WHERE org_id=$1")
        .bind(context.organization_id)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE model_connections SET is_default=true,authorized_by=$2 WHERE id=$1")
        .bind(connection)
        .bind(context.actor_id)
        .execute(&pool)
        .await?;
    let args = json!({"hostedBroker":true,"scope":scope,"callId":Uuid::new_v4(),"requestHash":"a".repeat(64),"provider":"openai.responses","modelId":"fixture-no-provider-call","inputBytes":500,"requestedOutputTokens":1024});
    let permit = permits::reserve(&state, &cfg, &args).await?;
    assert_eq!(permit["policy"]["invocationId"], json!(invocation));
    let call = id(&permit, "callId")?;
    let row =
        sqlx::query("SELECT hosted_broker,input_bytes FROM intelligence_model_calls WHERE id=$1")
            .bind(call)
            .fetch_one(&pool)
            .await?;
    assert!(row.get::<bool, _>("hosted_broker"));
    assert_eq!(row.get::<i64, _>("input_bytes"), 500);
    assert!(
        crate::intelligence::budgets::execute_legacy(
            &state,
            "budget.settle",
            json!({"scope":scope,"callId":call,"outputBytes":0}),
            false
        )
        .await
        .is_err()
    );
    let claimed = permits::claim(&state, &cfg, &smoke::claim(&permit)).await?;
    assert_eq!(claimed["invocation_id"], json!(invocation));
    let wire: i64 =
        sqlx::query_scalar("SELECT input_bytes FROM intelligence_model_calls WHERE id=$1")
            .bind(call)
            .fetch_one(&pool)
            .await?;
    assert_eq!(wire, 800);
    let mut complete = smoke::binding(&claimed);
    complete["outcome"] = json!("completed");
    complete["output_bytes"] = json!(100);
    assert!(permits::complete(&state, &cfg, &complete).await.is_err());
    complete["input_tokens"] = json!(40);
    complete["output_tokens"] = json!(20);
    permits::complete(&state, &cfg, &complete).await?;
    let row=sqlx::query("SELECT state,input_actual,output_actual,output_bytes_actual FROM intelligence_model_calls WHERE id=$1").bind(call).fetch_one(&pool).await?;
    assert_eq!(row.get::<String, _>("state"), "settled");
    assert_eq!(row.get::<i64, _>("input_actual"), 40);
    assert_eq!(row.get::<i64, _>("output_actual"), 20);
    assert_eq!(row.get::<i64, _>("output_bytes_actual"), 100);
    assert!(
        permits::claim(&state, &cfg, &smoke::claim(&permit))
            .await
            .is_err()
    );
    // Grant revocation is current authority even while the invocation is still running.
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(&pool)
        .await?;
    let mut next = args.clone();
    next["callId"] = json!(Uuid::new_v4());
    assert!(permits::reserve(&state, &cfg, &next).await.is_err());
    let (context, scope, _, _) =
        crate::intelligence::budgets::smoke::fixture(&state, "strict_tokens").await?;
    let connection = Uuid::new_v4();
    let mut enroll = smoke::enrollment(context.organization_id, connection, "platform");
    enroll["google_subject"] = json!("103490330938874148671");
    connections::enroll(&state, &cfg, &enroll).await?;
    sqlx::query("UPDATE model_connections SET is_default=false WHERE org_id=$1")
        .bind(context.organization_id)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE model_connections SET is_default=true,authorized_by=$2 WHERE id=$1")
        .bind(connection)
        .bind(context.actor_id)
        .execute(&pool)
        .await?;
    let mut strict = args.clone();
    strict["scope"] = scope;
    strict["callId"] = json!(Uuid::new_v4());
    strict["inputTokens"] = json!(10);
    assert!(permits::reserve(&state, &cfg, &strict).await.is_err());
    Ok(())
}
