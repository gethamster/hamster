//! Production authorization/reservation queries against a disposable PostgreSQL schema.
use super::*;
use anyhow::Context;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::sync::Arc;
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_model_budget_reservations_survive_restart() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("native_budget", 8).await?;
    let options = scratch.options();
    let pool = scratch.pool();
    let result = exercise(pool.clone(), options).await;
    scratch.drop().await?;
    result
}
async fn state(pool: PgPool) -> anyhow::Result<AppState> {
    Ok(AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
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
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    })
}
pub(crate) async fn fixture(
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
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,$5,'budget-native-session','system-agent','synthetic','chief','http://127.0.0.1:1/','budget-fixture')").bind(conversation).bind(org).bind(target).bind(actor).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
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
    studio_db::migrate(&pool).await?;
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
    let allowance = execute(&first, "budget.reserve", reserve(&scope, call, None, 200)).await?;
    assert_eq!(allowance["outputBytes"], 1024);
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
    // An unknown send owns the full remaining byte allowance after restart.
    assert!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&scope, Uuid::new_v4(), None, 200),
        )
        .await
        .is_err()
    );
    // Bounded terminal byte accounting does not invent a provider token receipt.
    let terminal = json!({"scope":scope,"callId":call,"outputBytes":600});
    let receipt = execute(&restarted, "budget.settle", terminal.clone()).await?;
    assert_eq!(receipt["bytesSettled"], true);
    assert_eq!(receipt["settled"], false);
    execute(&restarted, "budget.settle", terminal).await?;
    // A changed byte receipt cannot partially commit a newly supplied token receipt.
    assert!(
        execute(
            &restarted,
            "budget.settle",
            json!({"scope":scope,"callId":call,"inputTokens":11,"outputTokens":3,"outputBytes":601})
        )
        .await
        .is_err()
    );
    let pending: (String, Option<i64>) =
        sqlx::query_as("SELECT state,input_actual FROM intelligence_model_calls WHERE id=$1")
            .bind(call)
            .fetch_one(&restarted.pool)
            .await?;
    assert_eq!(pending, ("reserved".into(), None));
    // Input remains charged after completion, including another specialist's context.
    let mut child = scope.clone();
    child["sessionId"] = json!("budget-specialist-session");
    child["parentSessionId"] = scope["sessionId"].clone();
    child["parentCallId"] = json!("budget-specialist-call");
    child["specialist"] = json!("researcher");
    assert!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&child, Uuid::new_v4(), None, 825)
        )
        .await
        .is_err()
    );
    let second_call = Uuid::new_v4();
    let allowance = execute(
        &restarted,
        "budget.reserve",
        reserve(&child, second_call, None, 824),
    )
    .await?;
    assert_eq!(allowance["outputBytes"], 424);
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
    assert_eq!(usage["inputBytes"], 1024);
    assert_eq!(usage["outputBytes"], 600);
    assert_eq!(usage["reservedOutputBytes"], 424);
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
        json!({"scope":child,"callId":second_call,"inputTokens":42,"cacheReadTokens":25,"cacheWriteTokens":5,"outputTokens":8,"outputBytes":100}),
    )
    .await?;
    // Cache reads and writes are stored apart from uncached input and still charged with it.
    let stored: (i64, i64, i64) = sqlx::query_as(
        "SELECT input_actual,cache_read_actual,cache_write_actual FROM intelligence_model_calls WHERE id=$1",
    )
    .bind(second_call)
    .fetch_one(&restarted.pool)
    .await?;
    assert_eq!(stored, (42, 25, 5));
    let usage = usage_for_invocation(&restarted, &context, invocation).await?;
    assert_eq!(usage["inputTokens"], 12);
    assert_eq!(usage["cacheReadTokens"], 25);
    assert_eq!(usage["cacheWriteTokens"], 5);
    // Settlement is idempotent, cannot change reported usage, and cannot cross actors.
    let settled = json!({"scope":child,"callId":second_call,"inputTokens":42,"cacheReadTokens":25,"cacheWriteTokens":5,"outputTokens":8,"outputBytes":100});
    execute(&restarted, "budget.settle", settled.clone()).await?;
    let mut changed = settled.clone();
    changed["outputTokens"] = json!(7);
    assert!(execute(&restarted, "budget.settle", changed).await.is_err());
    // Moving tokens between cached and uncached input is a changed receipt too.
    let mut changed = settled.clone();
    changed["cacheReadTokens"] = json!(0);
    assert!(execute(&restarted, "budget.settle", changed).await.is_err());
    let mut changed = settled.clone();
    changed["outputBytes"] = json!(99);
    assert!(execute(&restarted, "budget.settle", changed).await.is_err());
    let usage = usage_for_invocation(&restarted, &context, invocation).await?;
    assert_eq!(usage["outputBytes"], 700);
    assert_eq!(usage["reservedOutputBytes"], 0);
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
            "budget.settle",
            json!({"scope":strict,"callId":strict_call,"outputBytes":100})
        )
        .await
        .is_err()
    );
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
        json!({"scope":strict,"callId":strict_call,"inputTokens":80,"cacheReadTokens":20,"cacheWriteTokens":10,"outputTokens":10,"outputBytes":100}),
    )
    .await?;
    // Cached input counts against a strict budget exactly as uncached input did.
    assert_eq!(
        execute(
            &restarted,
            "budget.reserve",
            reserve(&strict, Uuid::new_v4(), Some(5), 200)
        )
        .await?["outputTokens"],
        5
    );
    concurrent_and_unknown_bytes(&restarted).await?;
    restarted_pool.close().await;
    Ok(())
}

async fn concurrent_and_unknown_bytes(state: &AppState) -> anyhow::Result<()> {
    let (_, scope, invocation, _) = fixture(state, "bounded_calls").await?;
    let calls = [Uuid::new_v4(), Uuid::new_v4()];
    let (a, b) = tokio::join!(
        execute(
            state,
            "budget.reserve",
            reserve(&scope, calls[0], None, 200)
        ),
        execute(
            state,
            "budget.reserve",
            reserve(&scope, calls[1], None, 200)
        ),
    );
    assert_ne!(
        a.is_ok(),
        b.is_ok(),
        "only one concurrent send may own the remaining allowance"
    );
    let winner = calls[usize::from(b.is_ok())];
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM intelligence_model_calls WHERE invocation_id=$1")
            .bind(invocation)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(rows, 1);
    let overrun = execute(
        state,
        "budget.settle",
        json!({"scope":scope,"callId":winner,"outputBytes":1025}),
    )
    .await?;
    assert_eq!(overrun["providerBudgetViolation"], true);
    let status: String =
        sqlx::query_scalar("SELECT state FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(status, "failed");
    assert!(
        execute(
            state,
            "budget.reserve",
            reserve(&scope, Uuid::new_v4(), None, 1)
        )
        .await
        .is_err()
    );

    let (context, scope, invocation, _) = fixture(state, "bounded_calls").await?;
    let legacy = Uuid::new_v4();
    // A settled legacy token receipt says nothing about its previously unbounded output bytes.
    sqlx::query("INSERT INTO intelligence_model_calls(id,invocation_id,session_id,request_hash,provider,model_id,input_bytes,input_reserved,output_reserved,state,input_actual,output_actual) VALUES($1,$2,$3,$4,'openai.responses','legacy',100,0,0,'settled',3,2)")
        .bind(legacy).bind(invocation).bind(text(&scope,"sessionId",256)?).bind("a".repeat(64)).execute(&state.pool).await?;
    assert!(
        execute(
            state,
            "budget.reserve",
            reserve(&scope, Uuid::new_v4(), None, 200)
        )
        .await
        .is_err()
    );
    assert!(
        execute(
            state,
            "budget.settle",
            json!({"scope":scope,"callId":legacy,"outputBytes":0})
        )
        .await
        .is_err()
    );
    // Totals recorded without a cache split (a permit completion) accept the agent's split once.
    let split =
        json!({"scope":scope,"callId":legacy,"inputTokens":3,"cacheReadTokens":2,"outputTokens":2});
    execute(state, "budget.settle", split.clone()).await?;
    execute(state, "budget.settle", split).await?;
    assert!(
        execute(
            state,
            "budget.settle",
            json!({"scope":scope,"callId":legacy,"inputTokens":3,"cacheReadTokens":1,"outputTokens":2})
        )
        .await
        .is_err()
    );
    let usage = usage_for_invocation(state, &context, invocation).await?;
    assert_eq!(
        (
            usage["inputTokens"].as_i64(),
            usage["cacheReadTokens"].as_i64()
        ),
        (Some(1), Some(2))
    );
    assert_eq!(usage["reservedOutputBytes"], 1024);
    assert_eq!(usage["pendingByteCalls"], 1);

    let (_, scope, _, _) = fixture(state, "bounded_calls").await?;
    for args in [
        reserve(&scope, Uuid::new_v4(), None, u64::MAX),
        json!({"scope":scope,"callId":Uuid::new_v4(),"outputBytes":u64::MAX}),
    ] {
        let capability = if args.get("inputBytes").is_some() {
            "budget.reserve"
        } else {
            "budget.settle"
        };
        assert!(execute(state, capability, args).await.is_err());
    }
    Ok(())
}
