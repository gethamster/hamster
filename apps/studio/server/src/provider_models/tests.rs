use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::http::StatusCode;

/// A connected OpenAI-compatible server serves models: its own model names, through the
/// agent's OpenAI chat model at the connection's base URL.
#[test]
fn an_openai_compatible_connection_is_a_model_choice() {
    assert_eq!(
        compatible("openai-compatible"),
        Some(ModelProvider::OpenAiCompatible)
    );
    assert!(selection::model_for_library(
        "openai-compatible",
        "qwen2.5:1.5b"
    ));
    assert!(selection::model_for_library(
        "openai-compatible",
        "org/model-7b"
    ));
    assert!(!selection::model_for_library(
        "openai-compatible",
        "../model"
    ));
    assert!(!selection::model_for_library("openai", "qwen2.5:1.5b"));
    let selection = Selection {
        provider: ModelProvider::OpenAiCompatible,
        model_id: "qwen2.5:1.5b".into(),
        base_url: Some("http://host.openshell.internal:11434/v1".into()),
        transport: None,
        context_window_tokens: None,
        context_window_unavailable: false,
        connection_id: Uuid::new_v4(),
        connection_revision: 1,
        work: "discovery",
        personal: false,
        personal_connection: false,
        personal_model: false,
        reasoning_effort: None,
        max_output_tokens: None,
    };
    assert_eq!(selection.wire_provider(), "openai.chat");
    let value = serde_json::to_value(&selection).unwrap();
    assert_eq!(value["baseUrl"], "http://host.openshell.internal:11434/v1");
}

#[test]
fn wire_provider_names_every_saved_provider() {
    let selection = |provider: ModelProvider, transport: Option<&str>| Selection {
        provider,
        model_id: "m".into(),
        base_url: None,
        transport: transport.map(str::to_owned),
        context_window_tokens: None,
        context_window_unavailable: false,
        connection_id: Uuid::new_v4(),
        connection_revision: 1,
        work: "discovery",
        personal: false,
        personal_connection: false,
        personal_model: false,
        reasoning_effort: None,
        max_output_tokens: None,
    };
    assert_eq!(
        selection(ModelProvider::OpenRouter, None).wire_provider(),
        "openrouter.chat"
    );
    assert_eq!(
        selection(ModelProvider::Tuara, None).wire_provider(),
        "tuara.chat"
    );
    assert_eq!(
        selection(ModelProvider::OpenAi, None).wire_provider(),
        "openai.responses"
    );
    assert_eq!(
        selection(ModelProvider::Anthropic, None).wire_provider(),
        "anthropic.messages"
    );
    assert_eq!(
        selection(ModelProvider::ChatGpt, None).wire_provider(),
        "codex.responses"
    );
    assert_eq!(
        selection(ModelProvider::OpenAiCompatible, Some("responses")).wire_provider(),
        "openai.responses"
    );
    assert_eq!(
        selection(ModelProvider::OpenAiCompatible, None).wire_provider(),
        "openai.chat"
    );
    assert_eq!(
        selection(ModelProvider::Vertex, None).wire_provider(),
        "google.vertex.chat"
    );
}
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_model_defaults_respect_scope_and_current_provider() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("model_defaults", 12).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    direct_provider_env();
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let csrf = session["csrfToken"].as_str().unwrap();
    let personal = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'model-settings-test','openrouter','oauth','openrouter','personal',$2,$2,'Mine',$3,$4,'active',true)")
        .bind(personal).bind(actor).bind(system_provider_library::connection_name(&personal.simple().to_string())).bind(system_provider_library::profile_name(&personal.simple().to_string())).execute(&pool).await?;
    let request = |role: &str| json!({"role":role,"scope":"personal","connectionId":personal,"modelId":"openai/test-model:free"});
    assert_eq!(
        http(
            &app,
            "/api/v1/models/settings",
            request("system"),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    let default_context = ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: None,
        audience: vec![actor],
        project_id: None,
        resource_id: None,
        policy_revision: 0,
        external_grant_id: None,
        capabilities: vec![],
    };
    unsafe {
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_TENANT");
    }
    assert!(
        selection::for_scope(
            &mut *state.pool.acquire().await?,
            &default_context,
            true,
            "system"
        )
        .await
        .is_err(),
        "an existing model choice must fail closed when installation placement is missing"
    );
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "model-settings-test");
    }
    assert!(
        selection::for_scope(
            &mut *state.pool.acquire().await?,
            &default_context,
            false,
            "system"
        )
        .await?
        .is_none()
    );
    assert_eq!(
        selection::for_scope(
            &mut *state.pool.acquire().await?,
            &default_context,
            true,
            "discovery"
        )
        .await?
        .unwrap()
        .connection_id,
        personal
    );
    // Without the hosted transport, the owner's own Chief conversation runs in the shared
    // workspace, which never carries personal providers: it uses the instance default.
    let scope = crate::model_access::smoke::conversation(&state, actor, org).await?;
    let chief: Uuid = serde_json::from_value(scope["conversationId"].clone())?;
    sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
        .bind(chief)
        .execute(&pool)
        .await?;
    let (_, chief_context) = crate::intelligence::budgets::scoped(&state, &scope).await?;
    assert!(
        selection::selected(&state, &chief_context).await?.is_none(),
        "a personal default must not select a provider the shared workspace cannot attach"
    );
    assert_eq!(
        http(
            &app,
            "/api/v1/models/settings",
            json!({"scope":"personal","role":"system","connectionId":null,"modelId":null}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    // Delivery has no job of its own any more: a choice for it is refused, with the reason.
    assert_eq!(
        http(
            &app,
            "/api/v1/models/settings",
            request("delivery"),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http(
            &app,
            "/api/v1/models/settings",
            request("discovery"),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    let listed = body(get(&app, "/api/v1/models/settings", &cookie).await).await;
    assert_eq!(listed["defaults"][0]["connectionId"], personal.to_string());
    // The member's coding agent preference: automatic until set, kept per member, and an
    // unknown name is refused with the choices.
    assert_eq!(listed["codingAgent"], Value::Null, "{listed}");
    let set = |value: Value| {
        http(
            &app,
            "/api/v1/models/coding-agent",
            json!({"codingAgent":value}),
            None,
            &cookie,
            csrf,
        )
    };
    assert_eq!(set(json!("codex")).await.status(), StatusCode::OK);
    let listed = body(get(&app, "/api/v1/models/settings", &cookie).await).await;
    assert_eq!(listed["codingAgent"], "codex", "{listed}");
    let refused = set(json!("native")).await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(
        body(refused)
            .await
            .to_string()
            .contains("Choose Claude Code, Codex or Cursor")
    );
    assert_eq!(set(Value::Null).await.status(), StatusCode::OK);
    let listed = body(get(&app, "/api/v1/models/settings", &cookie).await).await;
    assert_eq!(listed["codingAgent"], Value::Null, "{listed}");
    let claude = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'model-settings-test','claude-code','subscription','claude-code','personal',$2,$2,'Claude',$3,'claude-subscription','active',true)")
        .bind(claude).bind(actor).bind(format!("claude-sub-{}", &claude.simple().to_string()[..12])).execute(&pool).await?;
    let listed = body(get(&app, "/api/v1/models/settings", &cookie).await).await;
    assert!(
        listed["connections"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["id"] != claude.to_string()),
        "a subscription that cannot serve Studio's agent is not a model choice"
    );
    assert_eq!(
        listed["unusable"],
        json!([{"name":"Claude","scope":"personal","category":"Subscription"}]),
        "Models explains the connected provider it hides"
    );
    let context = ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: None,
        audience: vec![actor],
        project_id: None,
        resource_id: None,
        policy_revision: 0,
        external_grant_id: None,
        capabilities: vec![],
    };
    assert!(
        selection::for_scope(
            &mut *state.pool.acquire().await?,
            &context,
            false,
            "discovery"
        )
        .await?
        .is_none(),
        "personal provider must not enter shared workspace"
    );
    let selected = selection::for_scope(
        &mut *state.pool.acquire().await?,
        &context,
        true,
        "discovery",
    )
    .await?
    .unwrap();
    assert_eq!(selected.connection_id, personal);
    assert_eq!(selected.model_id, "openai/test-model:free");
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other')")
        .bind(other)
        .execute(&pool)
        .await?;
    assert!(
        connection(&state, other, personal).await.is_err(),
        "other member cannot load personal provider"
    );
    let other_context = ExecutionContext {
        actor_id: other,
        initiating_actor_id: other,
        ..context.clone()
    };
    assert!(
        selection::for_scope(
            &mut *state.pool.acquire().await?,
            &other_context,
            true,
            "discovery"
        )
        .await?
        .is_none()
    );
    sqlx::query("UPDATE provider_connections SET state='revoked',selected=false WHERE id=$1")
        .bind(personal)
        .execute(&pool)
        .await?;
    assert!(
        selection::for_scope(
            &mut *state.pool.acquire().await?,
            &context,
            true,
            "discovery"
        )
        .await?
        .is_none(),
        "a disconnected provider never blocks the work: it falls back to the default"
    );
    let cleared = json!({"scope":"personal","role":"discovery","connectionId":null,"modelId":null});
    assert_eq!(
        http(
            &app,
            "/api/v1/models/settings",
            cleared,
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(
        selection::for_scope(
            &mut *state.pool.acquire().await?,
            &context,
            true,
            "discovery"
        )
        .await?
        .is_none()
    );
    unsafe {
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_TENANT");
    }
    assert!(
        selection::for_scope(&mut *state.pool.acquire().await?, &context, true, "system")
            .await?
            .is_none(),
        "installations without provider choices retain their existing model transport"
    );
    Ok(())
}

/// Model choices without the hosted broker transport, for a test running in its own process.
fn direct_provider_env() {
    // The repository runs each database case in its own process.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "model-settings-test");
        // Direct-provider admission must not select the hosted broker transport.
        std::env::set_var(
            "STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON",
            serde_json::json!({
                "max_calls": 20, "max_input_bytes": 4_194_304,
                "max_output_bytes": 1_048_576, "max_output_tokens": 4096,
                "duration_seconds": 3600,
                "aggregate": {"max_calls": 200, "max_input_bytes": 67_108_864,
                    "max_output_bytes": 16_777_216, "window_seconds": 3600}
            })
            .to_string(),
        );
        for name in [
            "STUDIO_MODEL_TENANT_ID",
            "STUDIO_MODEL_BROKER_AUTHORITY",
            "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
            "STUDIO_VERTEX_BINDING_JSON",
            "STUDIO_VERTEX_POLICY_JSON",
            "STUDIO_VERTEX_TRANSPORT",
        ] {
            std::env::remove_var(name);
        }
    }
}

/// Chief's conversation, a delivery thread's conversation and a thread's work that has no
/// thread environment, with one instance provider whose Models rows each case saves.
struct Roles {
    state: AppState,
    actor: Uuid,
    connection: Uuid,
    chief: ExecutionContext,
    delivery: ExecutionContext,
    unplaced: ExecutionContext,
}

impl Roles {
    async fn create(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        direct_provider_env();
        let (state, _app, _cookie, session) = seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let connection = Uuid::new_v4();
        let name = connection.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'model-settings-test','codex','oauth','codex','instance',$2,'Instance',$3,$4,'active',true)")
            .bind(connection).bind(actor).bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&pool).await?;
        let scope = crate::model_access::smoke::conversation(&state, actor, org).await?;
        let conversation: Uuid = serde_json::from_value(scope["conversationId"].clone())?;
        sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
            .bind(conversation)
            .execute(&pool)
            .await?;
        let (_, chief) = crate::intelligence::budgets::scoped(&state, &scope).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Roles','roles')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&pool).await?;
        let thread_work = async |placed: bool| {
            let (thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
                .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&pool).await?;
            sqlx::query(
                "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Roles','Contract')",
            )
            .bind(thread)
            .execute(&pool)
            .await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,$6,'system-agent')")
                .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Roles',$5,now()+interval '1 hour')")
                .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&pool).await?;
            sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
                .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&pool).await?;
            if placed {
                sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-roles')")
                    .bind(thread).bind(Uuid::new_v4().to_string()).execute(&pool).await?;
            }
            anyhow::Ok(ExecutionContext {
                organization_id: org,
                actor_id: actor,
                initiating_actor_id: actor,
                conversation_id: Some(conversation),
                audience: vec![actor],
                project_id: Some(project),
                resource_id: Some(thread),
                policy_revision: 0,
                external_grant_id: Some(grant),
                capabilities: vec![],
            })
        };
        let delivery = thread_work(true).await?;
        let unplaced = thread_work(false).await?;
        Ok(Self {
            state,
            actor,
            connection,
            chief,
            delivery,
            unplaced,
        })
    }

    /// Save the instance's Models row for `role`; Default is the role `system`.
    async fn save(&self, role: &str, model: &str) -> anyhow::Result<()> {
        self.save_on(role, self.connection, model).await
    }

    /// Save the instance's Models row for `role` on `connection`.
    async fn save_on(&self, role: &str, connection: Uuid, model: &str) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,role,connection_id,model_id,updated_by) VALUES('model-settings-test','instance',$1,$2,$3,$4)")
            .bind(role).bind(connection).bind(model).bind(self.actor).execute(&self.state.pool).await?;
        Ok(())
    }

    /// Another instance connection of the same provider, revoked after a row was saved on it.
    async fn revoked(&self) -> anyhow::Result<Uuid> {
        let connection = Uuid::new_v4();
        let name = connection.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'model-settings-test','codex','oauth','codex','instance',$2,'Revoked',$3,$4,'revoked',false)")
            .bind(connection).bind(self.actor).bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&self.state.pool).await?;
        Ok(connection)
    }

    async fn model(&self, context: &ExecutionContext) -> anyhow::Result<Option<String>> {
        Ok(selection::selected(&self.state, context)
            .await?
            .map(|selection| selection.model_id))
    }
}

async fn with_roles(
    name: &str,
    case: impl AsyncFnOnce(&Roles) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create(name, 4).await?;
    let result = async { case(&Roles::create(scratch.pool()).await?).await }.await;
    scratch.drop().await?;
    result
}

/// What Studio hands the agent with the model it selected for `context`.
async fn handed(roles: &Roles, context: &ExecutionContext) -> anyhow::Result<Value> {
    Ok(
        selection::native(&roles.state, context, &json!({"role":"system"})).await?["selection"]
            .clone(),
    )
}

async fn set_reasoning(
    roles: &Roles,
    admin: bool,
    role: &str,
    effort: Option<&str>,
) -> AppResult<()> {
    settings::save_reasoning(
        &roles.state,
        roles.actor,
        admin,
        settings::SaveReasoning {
            scope: "instance".into(),
            role: role.into(),
            effort: effort.map(str::to_owned),
        },
    )
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_chief_reasons_at_the_discovery_setting_and_a_thread_at_medium()
-> anyhow::Result<()> {
    with_roles("chief_reasoning", async |roles| {
        catalog::set_for_test(json!([{"id":"particle-ai/particle-1","context_length":1_048_576,
            "reasoning":{"supported_efforts":["high","medium","low","max"],"default_effort":"high"}}]))
        .await;
        let openrouter = Uuid::new_v4();
        let name = openrouter.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'model-settings-test','openrouter','api-key','openrouter','instance',$2,'OpenRouter',$3,$4,'active',true)")
            .bind(openrouter).bind(roles.actor).bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&roles.state.pool).await?;
        roles.save_on("system", openrouter, "particle-ai/particle-1").await?;

        // No setting (Discovery Auto fallback when Jev is unavailable): defaults to `medium`
        // (24,576) even on `particle-1` whose own default is `high`.
        let chief = handed(roles, &roles.chief).await?;
        assert_eq!(chief["modelId"], "particle-ai/particle-1");
        assert_eq!(chief["reasoningEffort"], "medium");
        assert_eq!(chief["maxOutputTokens"], 24_576);

        set_reasoning(roles, true, "discovery", Some("low")).await?;
        let chief = handed(roles, &roles.chief).await?;
        assert_eq!(chief["reasoningEffort"], "low");
        assert_eq!(chief["maxOutputTokens"], 12_288);
        // A thread's delivery agent does not follow the Discovery setting.
        let delivery = handed(roles, &roles.delivery).await?;
        assert_eq!(delivery["reasoningEffort"], "medium");
        assert_eq!(delivery["maxOutputTokens"], 24_576);

        // A level this model does not offer is kept and not sent.
        set_reasoning(roles, true, "discovery", Some("xhigh")).await?;
        let chief = handed(roles, &roles.chief).await?;
        assert!(chief.get("reasoningEffort").is_none(), "{chief}");
        assert_eq!(chief["maxOutputTokens"], 49_152);
        let shown = settings::settings_for(&roles.state, roles.actor, true).await?;
        assert_eq!(shown["reasoning"], json!([{"scope":"instance","role":"discovery","effort":"xhigh"}]));
        assert_eq!(
            shown["reasoningOptions"]["instance"],
            json!({"supported":["low","medium","high","max"],"default":"high","adjustable":true})
        );

        set_reasoning(roles, true, "discovery", None).await?;
        assert_eq!(settings::settings_for(&roles.state, roles.actor, true).await?["reasoning"], json!([]));
        assert!(matches!(set_reasoning(roles, false, "discovery", Some("low")).await, Err(AppError::Forbidden)));
        assert!(matches!(set_reasoning(roles, true, "discovery", Some("turbo")).await, Err(AppError::Invalid(_))));
        assert!(matches!(set_reasoning(roles, true, "delivery", Some("low")).await, Err(AppError::Invalid(_))));

        // With no saved Discovery setting, Auto classifies a session once via Jev from its
        // opening non-pending, non-rejected user message in `backend_operations` and reuses
        // that tier across subsequent turns, while explicit overrides and Delivery skip Jev.
        use crate::chat::ambient::decide::{Answer, Answers};
        use std::collections::BTreeMap;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let jev_calls = Arc::new(AtomicUsize::new(0));
        let jev_calls_ref = jev_calls.clone();
        reasoning::set_classifier_for_test(Some(move |state: &str, _questions: &[_]| {
            jev_calls_ref.fetch_add(1, Ordering::SeqCst);
            let probs = if state.contains("root cause") || state.contains("security audit") {
                BTreeMap::from([("low".into(), 0.05), ("medium".into(), 0.15), ("high".into(), 0.80)])
            } else if state.contains("webhook retry") {
                BTreeMap::from([("low".into(), 0.10), ("medium".into(), 0.75), ("high".into(), 0.15)])
            } else {
                BTreeMap::from([("low".into(), 0.85), ("medium".into(), 0.10), ("high".into(), 0.05)])
            };
            Ok(Answers::from([("effort".into(), Answer::Choice(probs))]))
        }));

        let chief_conversation = roles.chief.conversation_id.expect("chief conversation");
        // Turn 1 classifies the session once as `low`.
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES($1,$2,$3,'turn-1','agent_message','turn-1',$4,'complete',clock_timestamp())")
            .bind(roles.chief.organization_id)
            .bind(chief_conversation)
            .bind(roles.actor)
            .bind(json!({"text": "hi", "sourceKind": "human"}))
            .execute(&roles.state.pool)
            .await?;
        let chief = handed(roles, &roles.chief).await?;
        assert_eq!(chief["reasoningEffort"], "low");
        assert_eq!(chief["maxOutputTokens"], 12_288);
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);

        // A second LLM step in turn 1 reuses the cached session tier without calling Jev.
        let step_two = handed(roles, &roles.chief).await?;
        assert_eq!(step_two["reasoningEffort"], "low");
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);

        // Subsequent turns with new operation_ids and different prompts reuse the session's
        // effort with zero additional Jev calls.
        for (op, text) in [
            ("turn-2", "Fix the webhook retry bug"),
            (
                "turn-3",
                "Do a root cause analysis of the race condition and propose a migration plan",
            ),
            ("turn-4", "thanks!"),
        ] {
            sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES($1,$2,$3,$4,'agent_message',$4,$5,'complete',clock_timestamp())")
                .bind(roles.chief.organization_id)
                .bind(chief_conversation)
                .bind(roles.actor)
                .bind(op)
                .bind(json!({"text": text, "sourceKind": "human"}))
                .execute(&roles.state.pool)
                .await?;
            let chief = handed(roles, &roles.chief).await?;
            assert_eq!(chief["reasoningEffort"], "low", "op={op}");
            assert_eq!(chief["maxOutputTokens"], 12_288, "op={op}");
            assert_eq!(jev_calls.load(Ordering::SeqCst), 1, "op={op}");
        }

        // Rejected and queued (`pending`) messages do not override the session or call Jev.
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES($1,$2,$3,'turn-rejected','agent_message','turn-rejected',$4,'rejected',clock_timestamp())")
            .bind(roles.chief.organization_id)
            .bind(chief_conversation)
            .bind(roles.actor)
            .bind(json!({"text": "Run a comprehensive architecture security audit", "sourceKind": "human"}))
            .execute(&roles.state.pool)
            .await?;
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES($1,$2,$3,'turn-queued','agent_message','turn-queued',$4,'pending',clock_timestamp())")
            .bind(roles.chief.organization_id)
            .bind(chief_conversation)
            .bind(roles.actor)
            .bind(json!({"text": "Run a comprehensive architecture security audit", "sourceKind": "human"}))
            .execute(&roles.state.pool)
            .await?;
        let chief = handed(roles, &roles.chief).await?;
        assert_eq!(chief["reasoningEffort"], "low");
        assert_eq!(chief["maxOutputTokens"], 12_288);
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);

        // An explicit Settings override bypasses Jev completely and wins over the session tier.
        set_reasoning(roles, true, "discovery", Some("high")).await?;
        let chief = handed(roles, &roles.chief).await?;
        assert_eq!(chief["reasoningEffort"], "high");
        assert_eq!(chief["maxOutputTokens"], 49_152);
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);
        set_reasoning(roles, true, "discovery", None).await?;

        // Delivery stays fixed at medium and skips Jev completely.
        let delivery = handed(roles, &roles.delivery).await?;
        assert_eq!(delivery["reasoningEffort"], "medium");
        assert_eq!(delivery["maxOutputTokens"], 24_576);
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);

        // Packaged Vertex default (`selection: null`): opt-in `packagedReasoningCapable`
        // returns top-level reasoningEffort & maxOutputTokens; legacy callers omit them.
        sqlx::query("DELETE FROM provider_model_defaults")
            .execute(&roles.state.pool)
            .await?;
        catalog::set_for_test(json!([{"id":"google/gemini-4-argon","context_length":1_048_576,
            "reasoning":{"supported_efforts":["low","medium","high"],"default_effort":"medium"}}]))
        .await;
        let legacy_packaged = selection::native(
            &roles.state,
            &roles.chief,
            &json!({"role":"discovery","model":{"provider":"vertex","modelId":"gemini-4-argon"}}),
        )
        .await?;
        assert!(legacy_packaged["selection"].is_null());
        assert_eq!(legacy_packaged["contextWindowTokens"], 1_048_576);
        assert!(legacy_packaged.get("reasoningEffort").is_none());
        assert!(legacy_packaged.get("maxOutputTokens").is_none());

        let capable_packaged = selection::native(
            &roles.state,
            &roles.chief,
            &json!({
                "role": "delivery", // Server derives discovery from context, never trusts args["role"].
                "model": {"provider": "vertex", "modelId": "gemini-4-argon"},
                "packagedReasoningCapable": true
            }),
        )
        .await?;
        assert!(capable_packaged["selection"].is_null());
        assert_eq!(capable_packaged["contextWindowTokens"], 1_048_576);
        assert_eq!(capable_packaged["reasoningEffort"], "low");
        assert_eq!(capable_packaged["maxOutputTokens"], 12_288);
        assert_eq!(jev_calls.load(Ordering::SeqCst), 1);

        // While the model list cannot be read, only an agent that knows the field is told so.
        catalog::set_unreadable_for_test();
        for capable in [false, true] {
            let packaged = selection::native(
                &roles.state,
                &roles.chief,
                &json!({"role":"discovery","contextWindowStateCapable":capable,
                    "model":{"provider":"vertex","modelId":"gemini-4-argon"}}),
            )
            .await?;
            assert!(packaged["contextWindowTokens"].is_null());
            let told = packaged.get("contextWindowUnavailable");
            assert_eq!(told, capable.then_some(&json!(true)));
        }
        // A limit the model's maker sets does not come from that list.
        let sonnet = "us.anthropic.claude-sonnet-4-5-20250929-v1:0";
        let known = catalog::advertised_window("bedrock", sonnet).await;
        assert_eq!(known, catalog::Window::Tokens(200_000));
        catalog::set_for_test(json!([{"id":"google/gemini-4-argon","context_length":1_048_576,
            "reasoning":{"supported_efforts":["low","medium","high"],"default_effort":"medium"}}]))
        .await;

        // Unconfigured Jev falls back safely to `medium` (24,576) without failing.
        reasoning::set_classifier_for_test(None::<fn(&str, &[_]) -> Result<Answers, String>>);
        let fallback_packaged = selection::native(
            &roles.state,
            &roles.chief,
            &json!({
                "role": "discovery",
                "model": {"provider": "vertex", "modelId": "gemini-4-argon"},
                "packagedReasoningCapable": true
            }),
        )
        .await?;
        assert!(fallback_packaged["selection"].is_null());
        assert_eq!(fallback_packaged["reasoningEffort"], "medium");
        assert_eq!(fallback_packaged["maxOutputTokens"], 24_576);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_chief_uses_platform_particle_instead_of_the_compiled_bedrock_model()
-> anyhow::Result<()> {
    with_roles("chief_platform_particle", async |roles| {
        let policy = std::env::var("STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON")?;
        // Like direct_provider_env, this runs in an isolated test process.
        unsafe {
            std::env::remove_var("STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON");
            std::env::set_var("STUDIO_MODEL_INTERACTIVE_POLICY_JSON", policy);
            std::env::set_var("STUDIO_MODEL_BROKER_AUTHORITY", "x".repeat(40));
            std::env::set_var("STUDIO_MODEL_TENANT_ID", "model-settings-test");
            std::env::set_var(
                "STUDIO_OPENROUTER_BINDING_JSON",
                json!({
                    "tenant_id":"model-settings-test","platform_connection":"derived",
                    "binding":{"model_id":"particle-ai/particle-1"}
                })
                .to_string(),
            );
        }
        let args = json!({"role":"discovery","packagedReasoningCapable":true,
            "model":{"provider":"bedrock","modelId":"us.anthropic.claude-sonnet-4-6"}});
        let reply = selection::native(&roles.state, &roles.chief, &args).await?;
        let choice = &reply["selection"];
        assert_eq!(choice["provider"], "openrouter");
        assert_eq!(choice["modelId"], "particle-ai/particle-1");
        assert!(choice["maxOutputTokens"].as_u64().is_some());
        assert!(choice.get("connectionId").is_none());
        assert!(
            selection::selected(&roles.state, &roles.chief)
                .await?
                .is_none()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_chief_uses_the_saved_discovery_model() -> anyhow::Result<()> {
    with_roles("chief_discovery_model", async |roles| {
        roles.save("system", "default-model").await?;
        roles.save("discovery", "discovery-model").await?;
        assert_eq!(
            roles.model(&roles.chief).await?.as_deref(),
            Some("discovery-model")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_chief_without_a_discovery_model_uses_the_default_model() -> anyhow::Result<()> {
    with_roles("chief_default_model", async |roles| {
        assert_eq!(
            roles.model(&roles.chief).await?,
            None,
            "with no Models row Chief keeps the installation default"
        );
        roles.save("system", "default-model").await?;
        assert_eq!(
            roles.model(&roles.chief).await?.as_deref(),
            Some("default-model")
        );
        Ok(())
    })
    .await
}

/// A Discovery row whose connection was revoked after it was saved leaves Chief on the
/// Default model, what it ran on before Discovery applied to it.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_chief_on_a_revoked_discovery_connection_uses_the_default_model()
-> anyhow::Result<()> {
    with_roles("chief_stale_discovery", async |roles| {
        roles.save("system", "default-model").await?;
        let revoked = roles.revoked().await?;
        roles
            .save_on("discovery", revoked, "discovery-model")
            .await?;
        assert_eq!(
            roles.model(&roles.chief).await?.as_deref(),
            Some("default-model")
        );
        Ok(())
    })
    .await
}

/// A disconnected provider never blocks Chief: with the Default row unusable too, Chief
/// runs on the installation default, and a model saved on a new connection applies at once.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_chief_with_discovery_and_default_unusable_uses_the_installation_default()
-> anyhow::Result<()> {
    with_roles("chief_both_unusable", async |roles| {
        let revoked = roles.revoked().await?;
        roles.save_on("system", revoked, "default-model").await?;
        roles
            .save_on("discovery", revoked, "discovery-model")
            .await?;
        assert_eq!(roles.model(&roles.chief).await?, None);
        sqlx::query("UPDATE provider_model_defaults SET connection_id=$1,model_id='reconnected-model' WHERE role='system'")
            .bind(roles.connection).execute(&roles.state.pool).await?;
        assert_eq!(
            roles.model(&roles.chief).await?.as_deref(),
            Some("reconnected-model")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_delivery_thread_runs_on_the_discovery_model() -> anyhow::Result<()> {
    with_roles("delivery_on_discovery", async |roles| {
        roles.save("system", "default-model").await?;
        roles.save("discovery", "discovery-model").await?;
        assert_eq!(
            roles.model(&roles.delivery).await?.as_deref(),
            Some("discovery-model")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_delegated_delivery_uses_the_members_endpoint_and_reports_the_call()
-> anyhow::Result<()> {
    with_roles("personal_delivery", async |roles| {
        let pool = &roles.state.pool;
        let context = &roles.delivery;
        let thread = context.resource_id.expect("delivery thread");
        let model = "mlx-community/Qwen4-35B-A3B-oQ6e-mtp";
        let endpoint = Uuid::new_v4();
        // Database cases run in separate processes.
        unsafe {
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "isolated-delivery-test-authority-00000000");
        }
        roles.save("system", "instance-default").await?;
        roles.save("discovery", "instance-discovery").await?;
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected,public_config)
                     VALUES($1,'model-settings-test','openai-compatible','api-key','openai','personal',$2,$2,'Mine','personal-endpoint','personal-endpoint','active',true,$3)")
            .bind(endpoint).bind(roles.actor)
            .bind(json!({"endpoint":"https://models.example/v1","models":model}))
            .execute(pool).await?;
        save_default(&roles.state, roles.actor, false, Save {
            scope: "personal".into(), role: "discovery".into(),
            connection_id: Some(endpoint), model_id: Some(model.into()),
        }).await?;
        sqlx::query("INSERT INTO team_delegations(conversation_id,operation_id,request_sha256,thread_id) VALUES($1,'delegate','fixture',$2)")
            .bind(roles.chief.conversation_id).bind(thread).execute(pool).await?;
        sqlx::query("UPDATE team_delivery_environments SET phase='requested' WHERE thread_id=$1")
            .bind(thread).execute(pool).await?;
        assert_eq!(roles.model(context).await?.as_deref(), Some(model));
        // Chief in the shared workspace never runs on a personal choice.
        assert_eq!(roles.model(&roles.chief).await?.as_deref(), Some("instance-discovery"));
        sqlx::query("UPDATE team_delivery_environments SET phase='active' WHERE thread_id=$1")
            .bind(thread).execute(pool).await?;
        let selection = handed(roles, context).await?;
        assert_eq!(selection["provider"], "openai-compatible");
        assert_eq!(selection["connectionId"], json!(endpoint));
        assert_eq!(selection["modelId"], model);
        assert_eq!(selection["baseUrl"], "https://models.example/v1");

        let scope = json!({"organizationId":context.organization_id,"conversationId":context.conversation_id,
            "actorId":roles.actor,"externalGrantId":context.external_grant_id,"sessionId":"delivery-session"});
        let call = Uuid::new_v4();
        let request = json!({"scope":scope,"callId":call,"provider":"openai.chat","modelId":selection["modelId"],
            "requestHash":"a".repeat(64),"inputBytes":500,"requestedOutputTokens":100});
        let admitted = budgets::try_execute_scoped(&roles.state, "budget.reserve", &request, Some((&roles.state, context)))
            .await?.expect("direct provider admission");
        assert_eq!(admitted["policy"]["connectionId"], selection["connectionId"]);
        let status = async || crate::team_work::status(&roles.state, roles.actor, context.organization_id, thread).await;
        assert!(status().await?["codingModel"].is_null(), "a reservation alone is not a call");
        budgets::try_execute(&roles.state, "budget.settle", &json!({"scope":scope,"callId":call,"outputBytes":42}))
            .await?.expect("direct call receipt");

        // A changed setting affects the next call, never the last call on the thread.
        sqlx::query("UPDATE provider_connections SET selected=false WHERE id=$1")
            .bind(endpoint).execute(pool).await?;
        assert_eq!(roles.model(context).await?.as_deref(), Some("instance-discovery"));
        let status = status().await?;
        assert_eq!(status["codingModel"], selection["modelId"]);
        assert_eq!(status["codingProvider"], selection["provider"]);
        assert_eq!(status["deliveryModel"]["connectionId"], selection["connectionId"]);
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_delivery_without_a_personal_choice_uses_the_instance_default()
-> anyhow::Result<()> {
    with_roles("delivery_instance_default", async |roles| {
        roles.save("system", "instance-default").await?;
        let selection = handed(roles, &roles.delivery).await?;
        assert_eq!(selection["connectionId"], json!(roles.connection));
        assert_eq!(selection["modelId"], "instance-default");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_saved_delivery_choice_is_ignored_and_hidden() -> anyhow::Result<()> {
    with_roles("delivery_row_ignored", async |roles| {
        roles.save("system", "default-model").await?;
        // A row saved before the Delivery job was removed.
        roles.save("delivery", "delivery-model").await?;
        assert_eq!(
            roles.model(&roles.chief).await?.as_deref(),
            Some("default-model")
        );
        assert_eq!(
            roles.model(&roles.delivery).await?.as_deref(),
            Some("default-model"),
            "a delivery reads the Discovery job, then Default, never a saved Delivery row"
        );
        let shown = settings::settings_for(&roles.state, roles.actor, true).await?;
        assert!(
            shown["defaults"]
                .as_array()
                .expect("defaults")
                .iter()
                .all(|row| row["role"] != "delivery"),
            "{shown}"
        );
        let refused = save_default(
            &roles.state,
            roles.actor,
            true,
            Save {
                scope: "instance".into(),
                role: "delivery".into(),
                connection_id: Some(roles.connection),
                model_id: Some("another".into()),
            },
        )
        .await;
        assert!(
            matches!(refused, Err(AppError::Invalid(ref m)) if m == settings::REMOVED_DELIVERY),
            "{refused:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_the_role_an_agent_sends_does_not_choose_chiefs_model() -> anyhow::Result<()> {
    with_roles("agent_role_ignored", async |roles| {
        roles.save("system", "default-model").await?;
        roles.save("discovery", "discovery-model").await?;
        roles.save("delivery", "delivery-model").await?;
        for role in ["system", "discovery", "delivery"] {
            let answer =
                selection::native(&roles.state, &roles.chief, &json!({"role":role})).await?;
            assert_eq!(
                answer["selection"]["modelId"], "discovery-model",
                "an agent sending {role}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_thread_work_without_an_environment_keeps_the_default_model() -> anyhow::Result<()>
{
    with_roles("unplaced_thread_default", async |roles| {
        roles.save("system", "default-model").await?;
        roles.save("discovery", "discovery-model").await?;
        assert_eq!(
            roles.model(&roles.unplaced).await?.as_deref(),
            Some("default-model"),
            "a thread's work is never Chief's, even before thread environments"
        );
        Ok(())
    })
    .await
}

const HOSTED_MISSING_TRANSPORT: &str = "hosted_provider_transport_not_configured";
const HOSTED_UNSUPPORTED_PROVIDER: &str = "provider_not_supported_on_hosted_transport";

fn hosted_eligibility_env(credentials: bool) -> anyhow::Result<()> {
    let cfg = crate::model_access::smoke::config();
    // Database cases run in separate processes because configuration is process-wide.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "hosted-eligibility-test");
        std::env::set_var(
            "STUDIO_VERTEX_BINDING_JSON",
            json!({"tenant_id":cfg.tenant,"binding":{
                "project_id":"system-test","location":"global","model_id":"gemini-4-argon",
                "service_account":"test-vertex@system-test.iam.gserviceaccount.com"}})
            .to_string(),
        );
        std::env::set_var(
            "STUDIO_VERTEX_POLICY_JSON",
            serde_json::to_string(&cfg.policy)?,
        );
        std::env::set_var("STUDIO_VERTEX_TRANSPORT", "broker");
        std::env::set_var(
            "STUDIO_VERTEX_BROKER_AUTHORITY",
            "isolated-eligibility-authority-not-a-production-secret",
        );
        for name in [
            "STUDIO_MODEL_TENANT_ID",
            "STUDIO_MODEL_BROKER_AUTHORITY",
            "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
        ] {
            std::env::remove_var(name);
        }
        if credentials {
            std::env::set_var(
                "STUDIO_PROVIDER_CREDENTIALS_CONFIG",
                "/fixture/operator-config",
            );
        } else {
            std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_CONFIG");
        }
    }
    Ok(())
}

async fn eligibility_connection(
    pool: &sqlx::PgPool,
    actor: Uuid,
    scope: &str,
    library: &str,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'hosted-eligibility-test',$2,'api-key',$2,$3,$4,$5,$2,$6,$7,'active',true)")
        .bind(id).bind(library).bind(scope).bind((scope == "personal").then_some(actor))
        .bind(actor).bind(system_provider_library::connection_name(&id.simple().to_string()))
        .bind(system_provider_library::profile_name(&id.simple().to_string())).execute(pool).await?;
    Ok(id)
}

fn eligibility_message(code: &str) -> &'static str {
    assert!(
        [HOSTED_MISSING_TRANSPORT, HOSTED_UNSUPPORTED_PROVIDER].contains(&code),
        "unexpected eligibility reason"
    );
    crate::error::ModelRefusal::from_code(code)
        .expect("a refusal code")
        .sentence()
}

async fn assert_eligibility_conflict(response: axum::response::Response, code: &str) {
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let payload = body(response).await;
    assert_eq!(payload["code"], code);
    assert_eq!(payload["retryable"], false);
    assert_eq!(payload["error"], eligibility_message(code));
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_runtime_missing_transport_is_typed_conflict() -> anyhow::Result<()> {
    hosted_runtime_conflict("openai", "gpt-test", HOSTED_MISSING_TRANSPORT).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_runtime_unsupported_provider_is_typed_conflict() -> anyhow::Result<()> {
    hosted_runtime_conflict("codex", "gpt-test", HOSTED_UNSUPPORTED_PROVIDER).await
}

async fn hosted_runtime_conflict(library: &str, model: &str, code: &str) -> anyhow::Result<()> {
    use axum::response::IntoResponse;

    let scratch = studio_db::test_util::TestSchema::create("hosted_runtime_eligibility", 8).await?;
    let result = async {
        let pool = scratch.pool();
        studio_db::migrate(&pool).await?;
        hosted_eligibility_env(code == HOSTED_UNSUPPORTED_PROVIDER)?;
        let (state, _, _, session) = seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let context = ExecutionContext {
            organization_id: org,
            actor_id: actor,
            initiating_actor_id: actor,
            conversation_id: None,
            audience: vec![actor],
            project_id: None,
            resource_id: None,
            policy_revision: 0,
            external_grant_id: None,
            capabilities: vec![],
        };
        for scope in ["personal", "instance"] {
            let connection = eligibility_connection(&pool, actor, scope, library).await?;
            sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES('hosted-eligibility-test',$1,$2,'system',$3,$4,$5)")
                .bind(scope).bind((scope == "personal").then_some(actor))
                .bind(connection).bind(model).bind(actor).execute(&pool).await?;
            let error = match selection::for_scope(&mut *state.pool.acquire().await?, &context, scope == "personal", "system").await {
                Err(error) => error,
                Ok(_) => panic!("hosted selection must reject unusable {scope} provider"),
            };
            assert_eligibility_conflict(error.into_response(), code).await;
            sqlx::query("DELETE FROM provider_model_defaults WHERE connection_id=$1")
                .bind(connection).execute(&pool).await?;
        }
        anyhow::Ok(())
    }.await;
    scratch.drop().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_settings_list_reports_scope_specific_eligibility() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("hosted_list_eligibility", 8).await?;
    let result = async {
        let pool = scratch.pool();
        studio_db::migrate(&pool).await?;
        hosted_eligibility_env(false)?;
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        let app = app.merge(router().with_state(state));
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let mut connections = Vec::new();
        for scope in ["personal", "instance"] {
            for library in ["openai", "codex"] {
                connections.push((
                    eligibility_connection(&pool, actor, scope, library).await?,
                    scope,
                    library,
                ));
            }
        }
        for configured in [false, true] {
            hosted_eligibility_env(configured)?;
            let response = get(&app, "/api/v1/models/settings", &cookie).await;
            assert_eq!(response.status(), StatusCode::OK);
            let listed = body(response).await;
            for (id, scope, library) in &connections {
                let entry = listed["connections"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry["id"] == id.to_string())
                    .expect("connected providers remain visible even when unusable");
                assert_eq!(entry["scope"], *scope);
                let reason = if *library == "codex" {
                    Some(HOSTED_UNSUPPORTED_PROVIDER)
                } else if !configured {
                    Some(HOSTED_MISSING_TRANSPORT)
                } else {
                    None
                };
                assert_eq!(entry["usable"], reason.is_none());
                if let Some(reason) = reason {
                    assert_eq!(entry["unusableReason"], reason);
                    assert_eq!(entry["unusableMessage"], eligibility_message(reason));
                } else {
                    assert!(entry.get("unusableReason").is_none_or(Value::is_null));
                    assert!(entry.get("unusableMessage").is_none_or(Value::is_null));
                }
            }
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_save_missing_transport_rejects_without_persistence() -> anyhow::Result<()>
{
    hosted_save_conflict("openai", HOSTED_MISSING_TRANSPORT).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_save_unsupported_provider_rejects_without_persistence()
-> anyhow::Result<()> {
    hosted_save_conflict("codex", HOSTED_UNSUPPORTED_PROVIDER).await
}

async fn hosted_save_conflict(library: &str, code: &str) -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("hosted_save_eligibility", 8).await?;
    let result = async {
        let pool = scratch.pool();
        studio_db::migrate(&pool).await?;
        hosted_eligibility_env(code == HOSTED_UNSUPPORTED_PROVIDER)?;
        let (state, app, cookie, session) = seed(pool.clone()).await?;
        let app = app.merge(router().with_state(state));
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let csrf = session["csrfToken"].as_str().unwrap();
        for scope in ["personal", "instance"] {
            let connection = eligibility_connection(&pool, actor, scope, library).await?;
            for existing in [false, true] {
                if existing {
                    sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES('hosted-eligibility-test','personal',$1,'system',$2,'gpt-original',$1)")
                        .bind(actor).bind(connection).execute(&pool).await?;
                }
                let response = http(
                    &app, "/api/v1/models/settings",
                    json!({"scope":"personal","role":"system","connectionId":connection,"modelId":"gpt-replacement"}),
                    None, &cookie, csrf,
                ).await;
                assert_eligibility_conflict(response, code).await;
                let defaults: Vec<(Uuid, String)> = sqlx::query_as(
                    "SELECT connection_id,model_id FROM provider_model_defaults WHERE tenant_id='hosted-eligibility-test'"
                ).fetch_all(&pool).await?;
                if existing {
                    assert_eq!(defaults, vec![(connection, "gpt-original".to_string())]);
                } else {
                    assert!(defaults.is_empty(), "rejected save must not create a default");
                }
                sqlx::query("DELETE FROM provider_model_defaults WHERE tenant_id='hosted-eligibility-test'")
                    .execute(&pool).await?;
            }
        }
        anyhow::Ok(())
    }.await;
    scratch.drop().await?;
    result
}

#[test]
#[ignore = "requires isolated process for provider transport environment"]
fn hosted_provider_predicate_distinguishes_all_three_outcomes() -> anyhow::Result<()> {
    use selection::HostedProviderUnusableReason::{
        HostedProviderTransportNotConfigured, ProviderNotSupportedOnHostedTransport,
    };

    hosted_eligibility_env(false)?;
    for library in ["openrouter", "tuara", "openai", "anthropic"] {
        let reason = selection::hosted_provider_unusable_reason(library)?;
        assert_eq!(reason, Some(HostedProviderTransportNotConfigured));
        assert_eq!(reason.unwrap().code(), HOSTED_MISSING_TRANSPORT);
        assert_eq!(
            reason.unwrap().message(),
            eligibility_message(HOSTED_MISSING_TRANSPORT)
        );
    }
    for library in ["codex", "gcp"] {
        let reason = selection::hosted_provider_unusable_reason(library)?;
        assert_eq!(reason, Some(ProviderNotSupportedOnHostedTransport));
        assert_eq!(reason.unwrap().code(), HOSTED_UNSUPPORTED_PROVIDER);
        assert_eq!(
            reason.unwrap().message(),
            eligibility_message(HOSTED_UNSUPPORTED_PROVIDER)
        );
    }

    hosted_eligibility_env(true)?;
    for library in ["openrouter", "tuara", "openai", "anthropic"] {
        assert_eq!(selection::hosted_provider_unusable_reason(library)?, None);
    }
    for library in ["codex", "gcp"] {
        assert_eq!(
            selection::hosted_provider_unusable_reason(library)?,
            Some(ProviderNotSupportedOnHostedTransport),
        );
    }

    unsafe {
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "isolated-native-eligibility-authority-not-a-production-secret",
        );
        std::env::set_var("STUDIO_VERTEX_TRANSPORT", "native");
        std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_CONFIG");
    }
    for library in ["openrouter", "tuara", "openai", "anthropic", "codex", "gcp"] {
        assert_eq!(selection::hosted_provider_unusable_reason(library)?, None);
    }
    Ok(())
}

mod coding_job;
mod key_refusal;
mod own_key;
