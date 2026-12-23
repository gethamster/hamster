//! The coding budget class against PostgreSQL: which paths admit it, how it is claimed and
//! settled, and how it counts beside the conversation's own calls.
use super::super::smoke::{binding, conversation, seed};
use super::super::{permits, platform, vertex};
use crate::{
    AppState,
    error::{AppError, ModelRefusal},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use studio_core::model_access_config::Policy;
use uuid::Uuid;

const AUTH: &str = "isolated-coding-class-authority-not-production-00";
/// The policy deployed on hosted instances, with no `coding` block.
const DEPLOYED: &str = r#"{"max_calls":12,"duration_seconds":600,"max_input_bytes":1048576,"max_output_bytes":524288,"max_output_tokens":2048,"aggregate":{"max_calls":100,"max_input_bytes":16777216,"max_output_bytes":8388608,"window_seconds":3600}}"#;

/// Brokered Vertex, the path where `hostedCoding` is true.
fn brokered(policy: Policy) -> vertex::Config {
    let mut cfg = vertex::Config::new(
        "tenant-fixture".into(),
        vertex::Binding {
            project_id: "system-test".into(),
            location: "global".into(),
            model_id: vertex::MODEL.into(),
            service_account: "test-vertex@system-test.iam.gserviceaccount.com".into(),
        },
        AUTH.into(),
        policy,
    )
    .unwrap();
    cfg.brokered = true;
    cfg
}
fn deployed() -> Policy {
    serde_json::from_str(DEPLOYED).unwrap()
}
/// A distinct request each time: a retry of one request replaces its unclaimed permit.
fn request(scope: &Value, class: Option<&str>) -> Value {
    let hash = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut args = json!({"hostedBroker":true,"scope":scope,"callId":Uuid::new_v4(),"requestHash":hash,
        "provider":vertex::PROVIDER,"modelId":vertex::MODEL,"inputBytes":500,"requestedOutputTokens":512});
    if let Some(class) = class {
        args["class"] = json!(class);
    }
    args
}
async fn reserve(state: &AppState, cfg: &vertex::Config, args: &Value) -> Result<Value, AppError> {
    vertex::execute(state, cfg, "budget.reserve", args).await
}
fn refusal(result: Result<Value, AppError>) -> Option<ModelRefusal> {
    match result {
        Err(AppError::ModelRefusal(refusal)) => Some(refusal),
        _ => None,
    }
}
/// A thread's delivery conversation: a thread in a project with a `team_work` row.
async fn delivery(pool: &PgPool, actor: Uuid, org: Uuid) -> anyhow::Result<Value> {
    let (project, thread, conversation, grant) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let session = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Coding',$3)")
        .bind(project)
        .bind(org)
        .bind(format!("coding-{}", project.simple()))
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Coding','Contract')")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,$7,'system-agent')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).bind(&session).execute(pool).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Coding',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(pool).await?;
    Ok(
        json!({"organizationId":org,"actorId":actor,"conversationId":conversation,"sessionId":session,"rootSessionId":session,"externalGrantId":grant}),
    )
}
/// Turn the `STUDIO_HOSTED_CODING` off-switch on or off for this process.
fn switch(on: bool) {
    unsafe { std::env::set_var("STUDIO_HOSTED_CODING", if on { "1" } else { "0" }) };
}
/// A Chief conversation and a delivery conversation of one member.
async fn fixture(pool: &PgPool) -> anyhow::Result<(AppState, Value, Value)> {
    // Each database test runs alone in its process (`scripts/database_tests.py`).
    switch(true);
    let (state, _, _, session) = seed(pool.clone()).await?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .unwrap()
        .parse()?;
    let actor: Uuid = session["user"]["id"].as_str().unwrap().parse()?;
    let chief = conversation(&state, actor, org).await?;
    let thread = delivery(pool, actor, org).await?;
    Ok((state, chief, thread))
}

/// Only a delivery conversation is admitted to the coding class. The same conversation is
/// refused on a broker without an installation model and on the choice its own agent runs
/// on; Chief's conversation is refused everywhere.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_coding_class_paths() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_class_paths", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, chief, thread) = fixture(&pool).await?;
        let cfg = brokered(deployed());
        // The off-switch refuses the class on brokered Vertex too.
        switch(false);
        let off = reserve(&state, &cfg, &request(&thread, Some("coding"))).await;
        assert!(matches!(off, Err(AppError::Forbidden)), "{off:?}");
        switch(true);
        let admitted = reserve(&state, &cfg, &request(&thread, Some("coding"))).await;
        assert!(admitted.is_ok(), "{admitted:?}");
        let outside = reserve(&state, &cfg, &request(&chief, Some("coding"))).await;
        assert!(matches!(outside, Err(AppError::Forbidden)), "{outside:?}");
        assert!(reserve(&state, &cfg, &request(&chief, None)).await.is_ok());
        // The non-Vertex hosted broker (`STUDIO_MODEL_*`).
        let mut other = request(&thread, Some("coding"));
        other["provider"] = json!("openai.responses");
        other["modelId"] = json!("fixture-no-provider-call");
        let broker = permits::reserve(&state, &super::super::smoke::config(), &other).await;
        assert!(matches!(broker, Err(AppError::Forbidden)), "{broker:?}");
        // The thread's own choice: refused before anything reads the hosted configuration,
        // which this process does not have (that would answer 503, not 403). Only the
        // team's Default serves coding.
        let selection = crate::provider_models::Selection {
            transport: None,
            provider: crate::provider_models::ModelProvider::OpenRouter,
            model_id: "fixture/model".into(),
            base_url: None,
            context_window_tokens: None,
            context_window_unavailable: false,
            connection_id: Uuid::new_v4(),
            connection_revision: 1,
            work: "delivery",
            personal: true,
            personal_connection: false,
            personal_model: false,
            reasoning_effort: None,
            max_output_tokens: None,
        };
        let mut selected = request(&thread, Some("coding"));
        selected["provider"] = json!("openrouter.chat");
        selected["modelId"] = json!("fixture/model");
        let result = permits::reserve_selected(&state, &cfg.admission, &selected, &selection).await;
        assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
        let classes: Vec<(String, i64)> = sqlx::query_as(
            "SELECT class,count(*) FROM model_call_permits GROUP BY class ORDER BY class",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            classes,
            vec![("coding".into(), 1), ("conversation".into(), 1)]
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The deployed policy, end to end: a conversation past its hourly amounts goes on and leaves
/// coding calls, and a used coding window (300 calls) stops coding only.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_deployed_policy_counts_coding_apart() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_deployed", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, thread) = fixture(&pool).await?;
        let cfg = brokered(deployed());
        for _ in 0..12 {
            reserve(&state, &cfg, &request(&thread, None)).await?;
        }
        for _ in 0..300 {
            reserve(&state, &cfg, &request(&thread, Some("coding"))).await?;
        }
        assert_eq!(
            refusal(reserve(&state, &cfg, &request(&thread, Some("coding"))).await),
            Some(ModelRefusal::ConversationModelBudgetUsed)
        );
        // The conversation is admitted past its 12 calls while coding is used.
        reserve(&state, &cfg, &request(&thread, None)).await?;
        assert_eq!(
            refusal(reserve(&state, &cfg, &request(&thread, Some("coding"))).await),
            Some(ModelRefusal::ConversationModelBudgetUsed)
        );
        // 313 calls in one aggregate window of 100: coding calls count apart.
        let (conversation, coding): (i64, i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE class='conversation'),count(*) FILTER (WHERE class='coding') FROM model_call_permits")
            .fetch_one(&pool).await?;
        assert_eq!((conversation, coding), (13, 300));
        let windows: Vec<(String, i32, i64, i64, i64)> = sqlx::query_as("SELECT class,max_calls,max_input_bytes,max_output_bytes,max_output_tokens FROM model_interactive_budgets WHERE deadline>now() ORDER BY class")
            .fetch_all(&pool).await?;
        assert_eq!(
            windows,
            vec![
                ("coding".into(), 300, 67_108_864, 16_777_216, 16_384),
                ("conversation".into(), 12, 1_048_576, 524_288, 2048)
            ]
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A coding permit is claimed, topped up to the broker's wire size from the coding
/// allowance, and settled like any other.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_coding_permit_is_claimed_topped_up_and_settled() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_claim", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, thread) = fixture(&pool).await?;
        let cfg = brokered(deployed());
        let permit = reserve(&state, &cfg, &request(&thread, Some("coding"))).await?;
        let claim = json!({"tenant_id":"tenant-fixture","permit":permit["callPermit"],
            "route":vertex::PROVIDER,"model_id":vertex::MODEL,"wire_sha256":"b".repeat(64),
            "input_bytes":900,"max_output_tokens":512});
        let lease = permits::claim(&state, &cfg.admission, &claim).await?;
        let (class, input): (String, i64) =
            sqlx::query_as("SELECT class,input_reserved FROM model_call_permits WHERE call_id=$1")
                .bind(permit["callId"].as_str().unwrap().parse::<Uuid>()?)
                .fetch_one(&pool)
                .await?;
        assert_eq!((class.as_str(), input), ("coding", 900));
        let aggregate: Uuid =
            sqlx::query_scalar("SELECT id FROM model_aggregate_budgets WHERE deadline>now()")
                .fetch_one(&pool)
                .await?;
        let mut conn = pool.acquire().await?;
        let conversations = permits::budget_usage(&mut conn, aggregate, true).await?;
        assert_eq!(conversations.get::<i64, _>("calls"), 0);
        drop(conn);
        let mut settle = binding(&lease);
        settle["outcome"] = json!("completed");
        settle["output_bytes"] = json!(100);
        settle["input_tokens"] = json!(10);
        settle["output_tokens"] = json!(5);
        permits::complete(&state, &cfg.admission, &settle).await?;
        let outcome: String = sqlx::query_scalar(
            "SELECT completion->>'outcome' FROM model_call_permits WHERE class='coding'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(outcome, "completed");
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Concurrent coding reservations at a window's edge: the window's lock admits exactly the
/// calls left.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_concurrent_coding_reservations_never_exceed_the_window() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_concurrent", 8).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, thread) = fixture(&pool).await?;
        let mut policy = deployed();
        policy.coding = Some(studio_core::model_access_config::Coding {
            max_calls: 3,
            ..Default::default()
        });
        let cfg = brokered(policy);
        for _ in 0..2 {
            reserve(&state, &cfg, &request(&thread, Some("coding"))).await?;
        }
        let racing: Vec<_> = (0..4)
            .map(|_| {
                let (state, cfg, args) =
                    (state.clone(), cfg.clone(), request(&thread, Some("coding")));
                tokio::spawn(async move { reserve(&state, &cfg, &args).await })
            })
            .collect();
        let mut admitted = 0;
        for task in racing {
            match task.await? {
                Ok(_) => admitted += 1,
                Err(error) => assert_eq!(
                    refusal(Err(error)),
                    Some(ModelRefusal::ConversationModelBudgetUsed)
                ),
            }
        }
        assert_eq!(admitted, 1);
        let calls: i64 =
            sqlx::query_scalar("SELECT count(*) FROM model_call_permits WHERE class='coding'")
                .fetch_one(&pool)
                .await?;
        assert_eq!(calls, 3);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A new thread environment starts with the flag `desired` sends, so brokered Vertex gives
/// it no needless provider refresh.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_new_environment_starts_with_the_hosted_coding_flag() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_placed", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (_, _, thread) = fixture(&pool).await?;
        // This test runs alone in its process (`scripts/database_tests.py`).
        unsafe {
            std::env::set_var(
                "STUDIO_VERTEX_BINDING_JSON",
                json!({"tenant_id":"tenant-fixture","binding":{
                "project_id":"system-test","location":"global","model_id":vertex::MODEL,
                "service_account":"test-vertex@system-test.iam.gserviceaccount.com"}})
                .to_string(),
            );
            std::env::set_var("STUDIO_VERTEX_POLICY_JSON", DEPLOYED);
            std::env::set_var("STUDIO_VERTEX_TRANSPORT", "broker");
            std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", AUTH);
        }
        switch(false);
        assert!(!crate::provider_models::hosted_coding());
        // Absent is on.
        unsafe { std::env::remove_var("STUDIO_HOSTED_CODING") };
        assert!(crate::provider_models::hosted_coding());
        let conversation: Uuid = thread["conversationId"].as_str().unwrap().parse()?;
        let id: Uuid =
            sqlx::query_scalar("SELECT thread_id FROM team_work WHERE conversation_id=$1")
                .bind(conversation)
                .fetch_one(&pool)
                .await?;
        let mut tx = pool.begin().await?;
        crate::team_work::minion::place_in_tx(&mut tx, id).await?;
        tx.commit().await?;
        let seeded: bool = sqlx::query_scalar(
            "SELECT hosted_coding FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await?;
        assert!(seeded);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The credential service a claim of the team's own connection exports from.
struct TeamKey;
#[async_trait::async_trait]
impl system_sandbox_credential_relay::Source for TeamKey {
    async fn resolve(
        &self,
        _: &str,
        provider: &str,
        keys: &[String],
        _: u64,
    ) -> Result<
        std::collections::HashMap<
            String,
            system_sandbox_credential_relay::proto::openshell::v1::ProviderCredentialValue,
        >,
        tonic::Status,
    > {
        assert_eq!(
            (provider, keys),
            ("team-router", &["OPENROUTER_API_KEY".to_owned()][..])
        );
        Ok([(
            keys[0].clone(),
            system_sandbox_credential_relay::proto::openshell::v1::ProviderCredentialValue {
                value: "fixture-team-key".into(),
                expiration_time: None,
            },
        )]
        .into())
    }
}

const PARTICLE: &str = "particle-ai/particle-1";

/// A hosted installation whose own model is `platform`: Particle-1 through OpenRouter, or
/// brokered Vertex. Database tests run in separate processes.
fn hosted(platform: &str) {
    let policy = DEPLOYED;
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "tenant-fixture");
        std::env::set_var(
            "STUDIO_PROVIDER_CREDENTIALS_CONFIG",
            "/fixture/operator-config",
        );
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "isolated-harness-authority-not-production-000",
        );
        if platform == PARTICLE {
            std::env::set_var("STUDIO_MODEL_TENANT_ID", "tenant-fixture");
            std::env::set_var("STUDIO_MODEL_BROKER_AUTHORITY", AUTH);
            std::env::set_var("STUDIO_MODEL_INTERACTIVE_POLICY_JSON", policy);
            std::env::set_var(
                "STUDIO_OPENROUTER_BINDING_JSON",
                json!({"tenant_id":"tenant-fixture",
                "platform_connection":"derived","binding":{"model_id":PARTICLE}})
                .to_string(),
            );
            return;
        }
        std::env::set_var(
            "STUDIO_VERTEX_BINDING_JSON",
            json!({"tenant_id":"tenant-fixture","binding":{
            "project_id":"system-test","location":"global","model_id":vertex::MODEL,
            "service_account":"test-vertex@system-test.iam.gserviceaccount.com"}})
            .to_string(),
        );
        std::env::set_var("STUDIO_VERTEX_POLICY_JSON", policy);
        std::env::set_var("STUDIO_VERTEX_TRANSPORT", "broker");
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", AUTH);
    }
}

/// The team's own OpenRouter connection for the instance.
async fn team_router(pool: &PgPool, actor: &Value) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'tenant-fixture','openrouter','api-key','openrouter','instance',$2,'Team','team-router','team-router','active',true)")
        .bind(id).bind(serde_json::from_value::<Uuid>(actor.clone())?).execute(pool).await?;
    *crate::provider_models::credentials::TEST_SOURCE
        .lock()
        .unwrap() = Some(std::sync::Arc::new(TeamKey));
    Ok(id)
}
async fn choose(pool: &PgPool, role: &str, connection: Uuid, model: &str) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,role,connection_id,model_id,updated_by) SELECT 'tenant-fixture','instance',$1,id,$3,created_by FROM provider_connections WHERE id=$2")
        .bind(role).bind(connection).bind(model).execute(pool).await?;
    Ok(())
}

/// A coding call as an agent sends it: `current` ones say that Studio named their model.
fn coding_call(scope: &Value, provider: &str, model: &str, current: bool) -> Value {
    let mut args = request(scope, Some("coding"));
    args["provider"] = json!(provider);
    args["modelId"] = json!(model);
    if current {
        args["codingModel"] = json!(true);
    }
    args
}
async fn call(state: &AppState, args: &Value) -> Result<Value, AppError> {
    crate::intelligence::budgets::execute(state, "budget.reserve", args.clone()).await
}
/// Who a reserved call is paid through: the installation's connection (Hamster pays the
/// provider and charges the workspace) or the team's own, named by its id.
async fn payer(pool: &PgPool, args: &Value) -> anyhow::Result<(bool, Option<Uuid>)> {
    Ok(sqlx::query_as("SELECT connection_id IS NOT NULL,provider_connection_id FROM model_call_permits WHERE call_id=$1 AND class='coding'")
        .bind(serde_json::from_value::<Uuid>(args["callId"].clone())?).fetch_one(pool).await?)
}
fn wire_claim(permit: &Value, provider: &str, model: &str) -> Value {
    json!({"tenant_id":"tenant-fixture","permit":permit["callPermit"],"route":provider,"model_id":model,
        "wire_sha256":"b".repeat(64),"input_bytes":900,"max_output_tokens":512})
}

/// Hosted built-in coding runs on the team's Default, never Chief's choice, and on the
/// installation's model only when the team has no Default.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_coding_follows_the_teams_choice_and_not_chiefs() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_team_choice", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, chief, thread) = fixture(&pool).await?;
        hosted(vertex::MODEL);
        let admission = vertex::from_env()?.unwrap().admission;
        assert!(crate::provider_models::hosted_coding());
        let team = team_router(&pool, &thread["actorId"]).await?;
        choose(&pool, "discovery", team, "vendor/chief-only").await?;
        // Only Chief has a choice: coding stays on the installation's model.
        let installed = coding_call(&thread, vertex::PROVIDER, vertex::MODEL, true);
        call(&state, &installed).await?;
        assert_eq!(payer(&pool, &installed).await?, (true, None));
        let chiefs = coding_call(&thread, platform::ROUTER, "vendor/chief-only", true);
        assert!(call(&state, &chiefs).await.is_err());

        choose(&pool, "system", team, PARTICLE).await?;
        let default = coding_call(&thread, platform::ROUTER, PARTICLE, true);
        let permit = call(&state, &default).await?;
        assert_eq!(payer(&pool, &default).await?, (false, Some(team)));
        let lease = permits::claim(&state, &admission, &wire_claim(&permit, platform::ROUTER, PARTICLE)).await?;
        assert_eq!(lease["provider_credential"], "fixture-team-key");

        // Another Default: the next session uses it.
        sqlx::query("UPDATE provider_model_defaults SET model_id='vendor/coder' WHERE role='system'")
            .execute(&pool).await?;
        let own = coding_call(&thread, platform::ROUTER, "vendor/coder", true);
        call(&state, &own).await?;
        assert_eq!(payer(&pool, &own).await?, (false, Some(team)));
        // The model changed under a running session: its next call is refused, not moved.
        let stale = coding_call(&thread, platform::ROUTER, PARTICLE, true);
        assert!(matches!(call(&state, &stale).await, Err(AppError::Forbidden)));
        // An agent that names its own model still runs on the installation's model.
        let older = coding_call(&thread, vertex::PROVIDER, vertex::MODEL, false);
        call(&state, &older).await?;
        assert_eq!(payer(&pool, &older).await?, (true, None));

        // Chief's conversation gets no coding call, and the operator's off-switch holds.
        let outside = coding_call(&chief, platform::ROUTER, "vendor/coder", true);
        assert!(call(&state, &outside).await.is_err());
        switch(false);
        let off = coding_call(&thread, platform::ROUTER, "vendor/coder", true);
        assert!(call(&state, &off).await.is_err());
        switch(true);

        // The connection is gone: refused, with no other model in its place.
        sqlx::query("UPDATE provider_connections SET state='revoked',selected=false,revision=revision+1 WHERE id=$1")
            .bind(team).execute(&pool).await?;
        for (provider, model) in [(platform::ROUTER, "vendor/coder"), (vertex::PROVIDER, vertex::MODEL)] {
            let gone = coding_call(&thread, provider, model, true);
            assert!(matches!(call(&state, &gone).await, Err(AppError::Forbidden)), "{model}");
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Particle-1 as the hosted installation's own model is paid through Hamster's connection,
/// which the broker charges to the workspace. A lease with the team's key is not charged.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_particle_coding_is_charged_unless_the_team_brings_its_key()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_particle_payer", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, thread) = fixture(&pool).await?;
        hosted(PARTICLE);
        let admission = super::super::config::from_env()?.unwrap();
        let claim = async |args: &Value| {
            let permit = call(&state, args).await?;
            let claim = wire_claim(&permit, platform::ROUTER, PARTICLE);
            anyhow::Ok(permits::claim(&state, &admission, &claim).await?)
        };
        let team = team_router(&pool, &thread["actorId"]).await?;
        for current in [true, false] {
            let args = coding_call(&thread, platform::ROUTER, PARTICLE, current);
            let lease = claim(&args).await?;
            assert_eq!(payer(&pool, &args).await?, (true, None));
            assert!(lease.get("provider_credential").is_none(), "{lease}");
        }
        choose(&pool, "system", team, PARTICLE).await?;
        let args = coding_call(&thread, platform::ROUTER, PARTICLE, true);
        let lease = claim(&args).await?;
        assert_eq!(payer(&pool, &args).await?, (false, Some(team)));
        assert_eq!(lease["provider_credential"], "fixture-team-key");
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// `team.get` names the operation that answered a question, so the agent can tell Studio's
/// subscription answer (`subscription-connected:<question>`) from a person's without
/// reading its text. An unanswered question has no `answerOperation`.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_team_get_names_the_answer_operation() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("coding_answer_operation", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, scope) = fixture(&pool).await?;
        let id = |key: &str| scope[key].as_str().unwrap().parse::<Uuid>();
        let (org, actor) = (id("organizationId")?, id("actorId")?);
        let thread: Uuid = sqlx::query_scalar("SELECT thread_id FROM team_work WHERE conversation_id=$1")
            .bind(id("conversationId")?)
            .fetch_one(&pool)
            .await?;
        let (answered, open) = (Uuid::new_v4(), Uuid::new_v4());
        let operation = format!("subscription-connected:{answered}");
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id,answer,answered_by,answer_operation,answered_at) VALUES($1,$2,'ask-1','Connect a subscription?',$3,'Studio: Claude is now connected.',$3,$4,now())")
            .bind(answered).bind(thread).bind(actor).bind(&operation).execute(&pool).await?;
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-2','Which format?',$3)")
            .bind(open).bind(thread).bind(actor).execute(&pool).await?;
        let status = crate::team_work::status(&state, actor, org, thread).await?;
        let question = |wanted: Uuid| {
            status["questions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|q| q["id"] == json!(wanted))
                .cloned()
                .unwrap()
        };
        assert_eq!(question(answered)["answerOperation"], json!(operation));
        assert!(question(open).get("answerOperation").is_none());
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}
