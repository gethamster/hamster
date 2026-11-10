use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::http::StatusCode;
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
        selection::for_scope(&state, &default_context, true, "system")
            .await
            .is_err(),
        "an existing model choice must fail closed when installation placement is missing"
    );
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "model-settings-test");
    }
    assert!(
        selection::for_scope(&state, &default_context, false, "system")
            .await?
            .is_none()
    );
    assert_eq!(
        selection::for_scope(&state, &default_context, true, "discovery")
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
        selection::selected(&state, &chief_context, None)
            .await?
            .is_none(),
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
        StatusCode::OK
    );
    let listed = body(get(&app, "/api/v1/models/settings", &cookie).await).await;
    assert_eq!(listed["defaults"][0]["connectionId"], personal.to_string());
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
        selection::for_scope(&state, &context, false, "delivery")
            .await?
            .is_none(),
        "personal provider must not enter shared workspace"
    );
    let selected = selection::for_scope(&state, &context, true, "delivery")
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
        selection::for_scope(&state, &other_context, true, "delivery")
            .await?
            .is_none()
    );
    sqlx::query("UPDATE provider_connections SET state='revoked',selected=false WHERE id=$1")
        .bind(personal)
        .execute(&pool)
        .await?;
    assert!(
        selection::for_scope(&state, &context, true, "delivery")
            .await
            .is_err(),
        "explicit disconnected choice must not silently fall back"
    );
    let cleared = json!({"scope":"personal","role":"delivery","connectionId":null,"modelId":null});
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
        selection::for_scope(&state, &context, true, "delivery")
            .await?
            .is_none()
    );
    unsafe {
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_TENANT");
    }
    assert!(
        selection::for_scope(&state, &context, true, "system")
            .await?
            .is_none(),
        "installations without provider choices retain their existing model transport"
    );
    Ok(())
}
