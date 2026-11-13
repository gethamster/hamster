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
            let error = match selection::for_scope(&state, &context, scope == "personal", "system").await {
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
fn hosted_provider_predicate_distinguishes_relay_sandbox_and_missing() -> anyhow::Result<()> {
    use selection::HostedProviderUnusableReason::{
        HostedProviderTransportNotConfigured, ProviderNotSupportedOnHostedTransport,
    };

    let names = [
        "STUDIO_SANDBOX_ACCESS_TENANT",
        "STUDIO_SANDBOX_ACCESS_URL",
        "STUDIO_SANDBOX_ACCESS_CA_FILE",
        "SYSTEM_SERVICE_IDENTITY_FILE",
        "SYSTEM_SANDBOX_RUNTIME_MODE",
        "STUDIO_PROVIDER_CREDENTIALS_CONFIG",
        "STUDIO_VERTEX_BINDING_JSON",
        "STUDIO_VERTEX_POLICY_JSON",
        "STUDIO_VERTEX_TRANSPORT",
        "STUDIO_VERTEX_BROKER_AUTHORITY",
        "STUDIO_MODEL_TENANT_ID",
        "STUDIO_MODEL_BROKER_AUTHORITY",
        "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
        "STUDIO_HARNESS_SERVICE_SECRET",
    ];
    let previous: Vec<(String, Option<String>)> = names
        .iter()
        .map(|name| ((*name).to_owned(), std::env::var(name).ok()))
        .collect();

    let result = (|| -> anyhow::Result<()> {
        // Neither relay nor sandbox-access: supported libraries are not configured.
        hosted_eligibility_env(false)?;
        unsafe {
            for name in [
                "STUDIO_SANDBOX_ACCESS_URL",
                "STUDIO_SANDBOX_ACCESS_CA_FILE",
                "SYSTEM_SERVICE_IDENTITY_FILE",
            ] {
                std::env::remove_var(name);
            }
        }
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

        // Relay alone makes the four libraries usable.
        hosted_eligibility_env(true)?;
        unsafe {
            for name in [
                "STUDIO_SANDBOX_ACCESS_URL",
                "STUDIO_SANDBOX_ACCESS_CA_FILE",
                "SYSTEM_SERVICE_IDENTITY_FILE",
            ] {
                std::env::remove_var(name);
            }
        }
        for library in ["openrouter", "tuara", "openai", "anthropic"] {
            assert_eq!(selection::hosted_provider_unusable_reason(library)?, None);
        }
        for library in ["codex", "gcp"] {
            assert_eq!(
                selection::hosted_provider_unusable_reason(library)?,
                Some(ProviderNotSupportedOnHostedTransport),
            );
        }

        // Sandbox-access alone (no relay) is enough for the four libraries.
        hosted_eligibility_env(false)?;
        unsafe {
            std::env::set_var("STUDIO_SANDBOX_ACCESS_URL", "http://127.0.0.1:9");
            std::env::set_var(
                "SYSTEM_SERVICE_IDENTITY_FILE",
                "/tmp/studio-identity-not-used-by-predicate",
            );
            std::env::remove_var("STUDIO_SANDBOX_ACCESS_CA_FILE");
        }
        for library in ["openrouter", "tuara", "openai", "anthropic"] {
            assert_eq!(selection::hosted_provider_unusable_reason(library)?, None);
        }
        for library in ["codex", "gcp"] {
            assert_eq!(
                selection::hosted_provider_unusable_reason(library)?,
                Some(ProviderNotSupportedOnHostedTransport),
            );
        }

        // Without hosted transport, every library is usable regardless of export path.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-native-eligibility-authority-not-a-production-secret",
            );
            std::env::set_var("STUDIO_VERTEX_TRANSPORT", "native");
            std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_CONFIG");
            for name in [
                "STUDIO_SANDBOX_ACCESS_URL",
                "SYSTEM_SERVICE_IDENTITY_FILE",
            ] {
                std::env::remove_var(name);
            }
        }
        for library in ["openrouter", "tuara", "openai", "anthropic", "codex", "gcp"] {
            assert_eq!(selection::hosted_provider_unusable_reason(library)?, None);
        }
        Ok(())
    })();

    unsafe {
        for (name, value) in &previous {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
    result
}
