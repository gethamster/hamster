//! Production authorization/reservation queries against a disposable PostgreSQL schema.
use super::*;
use anyhow::Context;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc};
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_model_budget_reservations_survive_restart() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("native_budget_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let options = PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options.clone())
        .await?;
    let result = exercise(pool.clone(), options).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn state(pool: PgPool) -> anyhow::Result<AppState> {
    Ok(AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            bind: "127.0.0.1:0".parse()?,
            database_url: "isolated-regression".into(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "budget-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool).await?),
    })
}
async fn fixture(
    state: &AppState,
    kind: &str,
) -> anyhow::Result<(ExecutionContext, Value, Uuid, Uuid)> {
    let actor = Uuid::new_v4();
    let target = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Budget regression')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    for (id, parent, kind) in [
        (target, org, "thread"),
        (conversation, target, "conversation"),
    ] {
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(id)
        .bind(org)
        .bind(parent)
        .bind(kind)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,creator_id,creation_operation,adam_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,$5,'budget-native-session','system-agent','synthetic','chief','http://127.0.0.1:1/','budget-fixture')").bind(conversation).bind(org).bind(target).bind(actor).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut context = super::super::browser_context(state, actor, org, Some(target)).await?;
    context.conversation_id = Some(conversation);
    let grant=coordination::execute(state,&context,"automation.grant.create",json!({"operationId":Uuid::new_v4().to_string(),"targetId":target,"action":"agent.invoke","expiresAt":Utc::now()+chrono::Duration::hours(1),"maxInvocations":1,"tokenBudget":1000,"maxAttempts":1,"budgetKind":kind,"maxModelCalls":2,"maxInputBytes":1024,"maxOutputBytes":1024})).await.context("create grant")?;
    let grant = id(&grant, "id")?;
    context.automation_grant_id = Some(grant);
    let invocation=coordination::execute(state,&context,"invocation.create",json!({"operationId":Uuid::new_v4().to_string(),"grantId":grant,"targetId":target,"targetVersion":1,"action":"agent.invoke","arguments":{},"workRef":{"conversationId":conversation,"sessionId":"budget-native-session"},"maxTokens":100,"maxAttempts":1,"deadline":Utc::now()+chrono::Duration::minutes(10),"budgetKind":kind,"maxModelCalls":2,"maxInputBytes":1024,"maxOutputBytes":1024})).await.context("create invocation")?;
    let invocation = id(&invocation, "id")?;
    sqlx::query("UPDATE intelligence_invocations SET state='running',lease_id=$2,lease_until=now()+interval '2 minutes',work_ref=work_ref || jsonb_build_object('conversationId',$3::text,'sessionId','budget-native-session') WHERE id=$1").bind(invocation).bind(Uuid::new_v4()).bind(conversation.to_string()).execute(&state.pool).await?;
    sqlx::query("UPDATE agent_conversations SET automation_grant_id=$2 WHERE id=$1")
        .bind(conversation)
        .bind(grant)
        .execute(&state.pool)
        .await?;
    let scope = json!({"organizationId":org,"actorId":actor,"conversationId":conversation,"sessionId":"budget-native-session","rootSessionId":"budget-native-session"});
    Ok((context, scope, invocation, grant))
}
fn reserve(scope: &Value, call: Uuid, input: Option<u64>, bytes: u64) -> Value {
    json!({"scope":scope,"callId":call,"requestHash":"a".repeat(64),"provider":"openai.responses","modelId":"fixture-no-network","inputBytes":bytes,"inputTokens":input,"requestedOutputTokens":100})
}
async fn exercise(pool: PgPool, options: PgConnectOptions) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let first = state(pool.clone()).await?;
    let (context, scope, invocation, grant) = fixture(&first, "bounded_calls")
        .await
        .context("create bounded fixture")?;
    first
        .authz
        .check(
            context.actor_id,
            context.organization_id,
            id(&scope, "conversationId")?,
            "comment",
        )
        .await
        .context("conversation comment permission")?;
    let mut verified_context = super::super::browser_context(
        &first,
        context.actor_id,
        context.organization_id,
        context.resource_id,
    )
    .await?;
    verified_context.conversation_id = Some(id(&scope, "conversationId")?);
    verified_context.automation_grant_id = Some(grant);
    coordination::validate_automation_context(&first, &verified_context)
        .await
        .context("automation authority")?;
    super::super::channels::validate_native_context(&first, &verified_context)
        .await
        .context("channel authority")?;
    super::super::sources::revalidate(&first, &verified_context)
        .await
        .context("source authority")?;
    assert_eq!(
        execute(&first, "budget.policy", json!({"scope":scope}))
            .await
            .context("read policy")?["kind"],
        "bounded_calls"
    );
    assert!(
        execute(
            &first,
            "budget.reserve",
            reserve(&scope, Uuid::new_v4(), None, 1025)
        )
        .await
        .is_err()
    );
    // Budgets cannot be extended after approval, even by an accidental direct update.
    assert!(
        sqlx::query(
            "UPDATE intelligence_invocations SET max_model_calls=max_model_calls+1 WHERE id=$1"
        )
        .bind(invocation)
        .execute(&pool)
        .await
        .is_err()
    );
    assert!(sqlx::query("UPDATE intelligence_automation_grants SET expires_at=expires_at+interval '1 minute' WHERE id=$1").bind(grant).execute(&pool).await.is_err());
    let call = Uuid::new_v4();
    execute(&first, "budget.reserve", reserve(&scope, call, None, 200)).await?;
    // A new pool and authorization cache represent a restarted native caller/server process.
    let restarted_pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?;
    let restarted = state(restarted_pool.clone()).await?;
    assert!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&scope, call, None, 200)
        )
        .await
        .is_err()
    );
    execute(
        &restarted,
        "budget.reserve",
        reserve(&scope, Uuid::new_v4(), None, 200),
    )
    .await?;
    assert!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&scope, Uuid::new_v4(), None, 200)
        )
        .await
        .is_err()
    );
    let usage = usage_for_invocation(&restarted, &context, invocation).await?;
    assert_eq!(usage["pendingCalls"], 2);
    coordination::execute(
        &restarted,
        &context,
        "automation.grant.revoke",
        json!({"id":grant}),
    )
    .await?;
    assert!(
        execute(&restarted, "budget.policy", json!({"scope":scope}))
            .await
            .is_err()
    );
    execute(
        &restarted,
        "budget.settle",
        json!({"scope":scope,"callId":call,"inputTokens":42,"outputTokens":8}),
    )
    .await?;
    assert_eq!(
        usage_for_invocation(&restarted, &context, invocation).await?["inputTokens"],
        42
    );
    // Settlement is idempotent, cannot change reported usage, and cannot cross actors.
    let settled = json!({"scope":scope,"callId":call,"inputTokens":42,"outputTokens":8});
    execute(&restarted, "budget.settle", settled.clone()).await?;
    let mut changed = settled.clone();
    changed["outputTokens"] = json!(7);
    assert!(execute(&restarted, "budget.settle", changed).await.is_err());
    let mut grant_forged = settled.clone();
    grant_forged["scope"]["externalGrantId"] = json!(Uuid::new_v4());
    assert!(
        execute(&restarted, "budget.settle", grant_forged)
            .await
            .is_err()
    );
    let mut forged = settled;
    forged["scope"]["actorId"] = json!(Uuid::new_v4());
    assert!(execute(&restarted, "budget.settle", forged).await.is_err());

    let (_, strict, _, _) = fixture(&restarted, "strict_tokens").await?;
    assert!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&strict, Uuid::new_v4(), Some(100), 200)
        )
        .await
        .is_err()
    );
    let strict_call = Uuid::new_v4();
    let receipt = execute(
        &restarted,
        "budget.reserve",
        reserve(&strict, strict_call, Some(80), 200),
    )
    .await?;
    assert_eq!(receipt["outputTokens"], 20);
    assert!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&strict, Uuid::new_v4(), Some(1), 200)
        )
        .await
        .is_err()
    );
    execute(
        &restarted,
        "budget.settle",
        json!({"scope":strict,"callId":strict_call,"inputTokens":80,"outputTokens":10}),
    )
    .await?;
    assert_eq!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&strict, Uuid::new_v4(), Some(5), 200)
        )
        .await?["outputTokens"],
        5
    );
    restarted_pool.close().await;
    Ok(())
}
