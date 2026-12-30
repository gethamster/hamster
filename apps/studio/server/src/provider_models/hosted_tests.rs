use super::*;
use crate::model_access::smoke::{body, conversation, get, http, seed};
use std::sync::atomic::{AtomicUsize, Ordering};
use system_sandbox_credential_relay::{Source, proto::openshell::v1::ProviderCredentialValue};

struct Credentials {
    tenant: String,
    name: String,
    calls: AtomicUsize,
    revoke: Option<sqlx::PgPool>,
    delay: bool,
}

struct EndpointCredential;
#[async_trait::async_trait]
impl Source for EndpointCredential {
    async fn resolve(
        &self,
        _: &str,
        _: &str,
        keys: &[String],
        _: u64,
    ) -> Result<std::collections::HashMap<String, ProviderCredentialValue>, tonic::Status> {
        assert_eq!(keys, &["OPENAI_API_KEY"]);
        Ok([(
            "OPENAI_API_KEY".into(),
            ProviderCredentialValue {
                value: "endpoint-fixture-key".into(),
                expiration_time: None,
            },
        )]
        .into())
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_instance_endpoint_claim_is_capability_gated_and_uses_current_connection()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("endpoint_claim", 8).await?;
    let result = endpoint_claim(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn endpoint_claim(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::http::StatusCode;
    let claims = Claims::new(pool.clone()).await?;
    // The same registry selection machinery must authorize instance endpoints.
    sqlx::query("UPDATE provider_connections SET library_id='openai-compatible',slot='openai',scope='instance',owner_user_id=NULL,public_config=$2 WHERE id=$1")
        .bind(claims.provider).bind(json!({"endpoint":"https://models.example/v1","transport":"chat","models":"fixture-model"})).execute(&pool).await?;
    sqlx::query("UPDATE provider_model_defaults SET scope='instance',owner_user_id=NULL,model_id='fixture-model' WHERE connection_id=$1")
        .bind(claims.provider).execute(&pool).await?;
    *credentials::TEST_SOURCE.lock().unwrap() = Some(std::sync::Arc::new(EndpointCredential));
    unsafe {
        std::env::set_var("STUDIO_OPENAI_COMPATIBLE_ENDPOINTS", "1");
        std::env::remove_var("STUDIO_VERTEX_BROKER_URL");
    }
    // No broker advertisement: a connection never appears merely because rollout is set.
    assert!(!endpoints::available().await);
    let actor: Uuid = serde_json::from_value(claims.scope["actorId"].clone())?;
    assert!(
        settings_for(&claims.state, actor, true).await?["connections"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let broker = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().route("/capabilities", axum::routing::post(|| async {
            axum::Json(json!({"openaiCompatible":{"transports":["chat","responses"],"publicAddressesOnly":true}}))
        })).route("/endpoints/models", axum::routing::post(|axum::Json(asked): axum::Json<Value>| async move {
            assert_eq!(asked, json!({"base_url":"https://models.example/v1","api_key":"endpoint-fixture-key"}));
            axum::Json(json!({"models":[{"id":"fixture-model","name":"fixture-model","contextWindowTokens":131_072}]}))
        }))).await.unwrap();
    });
    unsafe {
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", origin);
    }
    assert!(endpoints::available().await);
    save_default(
        &claims.state,
        actor,
        true,
        Save {
            scope: "instance".into(),
            role: "system".into(),
            connection_id: Some(claims.provider),
            model_id: Some("fixture-model".into()),
        },
    )
    .await?;
    assert_eq!(
        settings_for(&claims.state, actor, true).await?["connections"][0]["usable"],
        true
    );
    assert_eq!(
        catalog_for(&claims.state, actor, claims.provider).await?["models"][0]["id"],
        "fixture-model"
    );
    // The connection was saved with its model ids and no size. Its server states the size, and
    // the conversation gets it without anybody saving the connection again.
    let context = crate::intelligence::budgets::scoped(&claims.state, &claims.scope)
        .await?
        .1;
    let native = selection::native(
        &claims.state,
        &context,
        &json!({"role":"discovery","endpointCapable":true}),
    )
    .await?;
    assert_eq!(native["selection"]["modelId"], "fixture-model");
    assert_eq!(native["selection"]["contextWindowTokens"], 131_072);
    catalog::set_for_test(json!([
        {"id":"openai/fixture-model","context_length":200_000,"supported_parameters":["tools"]}
    ]))
    .await;
    // Every other provider keeps the size the model list gives it: even with this connection
    // and this model id, the server's own size is not used.
    for provider in [
        ModelProvider::OpenAi,
        ModelProvider::OpenRouter,
        ModelProvider::Anthropic,
    ] {
        let other = Selection {
            provider,
            model_id: "fixture-model".into(),
            base_url: None,
            transport: None,
            context_window_tokens: None,
            context_window_unavailable: false,
            connection_id: claims.provider,
            connection_revision: native["selection"]["connectionRevision"].as_i64().unwrap(),
            work: "discovery",
            personal: false,
            personal_connection: false,
            personal_model: false,
            reasoning_effort: None,
            max_output_tokens: None,
        };
        let window = selection::window(&claims.state, actor, &other).await;
        assert_ne!(window.tokens(), Some(131_072), "{}", provider.as_str());
        assert_eq!(
            window,
            catalog::advertised_window(provider.as_str(), &other.model_id).await
        );
    }
    for (transport, route) in [("chat", "openai.chat"), ("responses", "openai.responses")] {
        sqlx::query("UPDATE provider_connections SET public_config=jsonb_set(public_config,'{transport}',$2::jsonb) WHERE id=$1")
            .bind(claims.provider).bind(json!(transport)).execute(&pool).await?;
        let request = json!({"scope":claims.scope,"hostedBroker":true,"callId":Uuid::new_v4(),"requestHash":if transport=="chat" {"a".repeat(64)}else{"c".repeat(64)},"provider":route,"modelId":"fixture-model","inputBytes":500,"requestedOutputTokens":100});
        let receipt = budgets::try_execute(&claims.state, "budget.reserve", &request)
            .await?
            .unwrap();
        assert!(receipt.get("provider_credential").is_none());
        let mut claim = json!({"tenant_id":claims.tenant,"permit":receipt["callPermit"],"route":route,"model_id":"fixture-model","wire_sha256":"b".repeat(64),"input_bytes":600,"max_output_tokens":100});
        let refused = http(
            &claims.app,
            "/internal/models/claim",
            claim.clone(),
            Some(BROKER_AUTHORITY),
            "",
            "",
        )
        .await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert!(!claims.claimed(&receipt).await?);
        claim["endpoint_capable"] = json!(true);
        let accepted = http(
            &claims.app,
            "/internal/models/claim",
            claim.clone(),
            Some(BROKER_AUTHORITY),
            "",
            "",
        )
        .await;
        assert_eq!(accepted.status(), StatusCode::OK);
        let lease = body(accepted).await;
        assert_eq!(lease["provider_endpoint"], "https://models.example/v1");
        assert_eq!(lease["provider_credential"], "endpoint-fixture-key");
        assert_eq!(
            http(
                &claims.app,
                "/internal/models/claim",
                claim,
                Some(BROKER_AUTHORITY),
                "",
                ""
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }
    broker.abort();
    Ok(())
}
#[async_trait::async_trait]
impl Source for Credentials {
    async fn resolve(
        &self,
        workspace: &str,
        provider: &str,
        keys: &[String],
        _: u64,
    ) -> Result<std::collections::HashMap<String, ProviderCredentialValue>, tonic::Status> {
        assert_eq!(workspace, self.tenant);
        assert_eq!(provider, self.name);
        assert_eq!(keys, &["OPENROUTER_API_KEY"]);
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.delay {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
        if let Some(pool) = &self.revoke {
            sqlx::query("UPDATE provider_connections SET state='revoked',selected=false,revision=revision+1 WHERE provider_name=$1")
                .bind(&self.name).execute(pool).await.unwrap();
        }
        Ok([(
            keys[0].clone(),
            ProviderCredentialValue {
                value: "fixture-key".into(),
                expiration_time: None,
            },
        )]
        .into())
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_personal_chief_uses_hosted_selected_provider_without_sharing_credentials()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("personal_chief_model", 8).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let mut cfg = crate::model_access::smoke::config();
    // Hold selected, direct and installation-fallback reservations concurrently.
    cfg.policy.max_output_bytes = 65_536;
    cfg.policy.aggregate.max_output_bytes = 131_072;
    let registry_tenant = "provider-registry-fixture";
    hosted_openrouter_env(&cfg, registry_tenant)?;
    let identity = crate::identity_fixture::Fixture::start().await?;
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let shared_scope = conversation(&state, actor, org).await?;
    let scope = conversation(&state, actor, org).await?;
    let conversation: Uuid = serde_json::from_value(scope["conversationId"].clone())?;
    sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    let (provider, name) = personal_openrouter(&pool, registry_tenant, actor).await?;
    let (scoped, context) = crate::intelligence::budgets::scoped(&state, &scope).await?;
    let choice = selected(&scoped, &context).await?.unwrap();
    assert_eq!(choice.provider, ModelProvider::OpenRouter);
    assert_eq!(choice.model_id, "particle-ai/particle-1");
    let (shared, shared_context) =
        crate::intelligence::budgets::scoped(&state, &shared_scope).await?;
    assert!(
        selected(&shared, &shared_context).await?.is_none(),
        "shared conversation must not use personal choice"
    );
    sqlx::query("UPDATE agent_conversations SET isolated=true WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    assert!(
        selected(&scoped, &context).await?.is_none(),
        "isolated discovery must not use Chief credentials"
    );
    sqlx::query("UPDATE agent_conversations SET isolated=false WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    let settings = body(get(&app, "/api/v1/models/settings", &cookie).await).await;
    assert_eq!(
        settings["installationDefault"],
        json!({"provider":"vertex","modelId":"gemini-4-argon","source":"installation"})
    );
    assert!(settings.to_string().find("fixture-key").is_none());
    let instance = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected) VALUES($1,$2,'openai','api-key','openai','instance',$3,'Shared',$4,$5,'active',true)")
        .bind(instance).bind(registry_tenant).bind(actor)
        .bind(system_provider_library::connection_name(&instance.simple().to_string()))
        .bind(system_provider_library::profile_name(&instance.simple().to_string())).execute(&pool).await?;
    sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,role,connection_id,model_id,updated_by) VALUES($1,'instance','system',$2,'gpt-shared',$3)")
        .bind(registry_tenant).bind(instance).bind(actor).execute(&pool).await?;
    assert_eq!(
        selected(&shared, &shared_context)
            .await?
            .unwrap()
            .connection_id,
        instance,
        "shared work inherits only the instance provider"
    );
    assert_eq!(
        selected(&scoped, &context).await?.unwrap().connection_id,
        provider,
        "personal Chief keeps the personal default ahead of the instance fallback"
    );
    // A teammate's turn in the same Chief conversation runs on their own choice: here the
    // instance's, never the starter's personal provider.
    let mut teammate = context.clone();
    teammate.actor_id = Uuid::new_v4();
    assert_eq!(
        selected(&scoped, &teammate).await?.unwrap().connection_id,
        instance,
        "a participant's turn never uses the starter's personal provider"
    );
    // A failed turn sends a person to their own choice only where that choice serves them.
    let serves = |person| selection::own_choice_serves(&pool, conversation, person);
    assert!(
        serves(actor).await?,
        "the starter's own choice serves Chief"
    );
    assert!(
        !serves(Uuid::new_v4()).await?,
        "a person outside the organization is not told how the conversation runs"
    );
    sqlx::query("UPDATE agent_conversations SET isolated=true WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    assert!(
        !serves(actor).await?,
        "isolated work runs on the instance's choice, so an administrator changes it"
    );
    sqlx::query("UPDATE agent_conversations SET isolated=false WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    let request = json!({"scope":scope,"hostedBroker":true,"callId":Uuid::new_v4(),
        "requestHash":"a".repeat(64),"provider":"openrouter.chat","modelId":"particle-ai/particle-1",
        "inputBytes":500,"requestedOutputTokens":100});
    let mut wrong_tenant = cfg.clone();
    wrong_tenant.tenant = "other-tenant".into();
    assert!(
        crate::model_access::reserve_selected(&state, &wrong_tenant, &request, &choice)
            .await
            .is_err()
    );
    wrong_tenant.tenant = registry_tenant.into();
    assert!(
        crate::model_access::reserve_selected(&state, &wrong_tenant, &request, &choice)
            .await
            .is_err(),
        "the registry namespace must not replace the configured admission namespace"
    );
    let native_binding = native_workspace(&state, &identity, &scope).await?;
    let mut native_request = request.clone();
    native_request["scope"]
        .as_object_mut()
        .unwrap()
        .remove("rootSessionId");
    let mut forged = native_request.clone();
    forged["scope"]["actorId"] = json!(Uuid::new_v4());
    assert_eq!(
        native_reserve(&state, &identity, native_binding, &scope, forged)
            .await
            .status(),
        axum::http::StatusCode::FORBIDDEN
    );
    let response = native_reserve(&state, &identity, native_binding, &scope, native_request).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let receipt = body(response).await;
    assert!(receipt["callPermit"].is_string());
    assert_eq!(receipt["connectionId"], json!(provider));
    assert!(
        receipt.get("provider_credential").is_none(),
        "guest never receives provider key"
    );
    let row = sqlx::query("SELECT * FROM model_call_permits WHERE call_id=$1")
        .bind(request["callId"].as_str().unwrap().parse::<Uuid>()?)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        row.get::<Option<Uuid>, _>("provider_connection_id"),
        Some(provider)
    );
    assert_eq!(row.get::<Option<Uuid>, _>("connection_id"), None);
    assert_eq!(row.get::<String, _>("tenant_id"), cfg.tenant);
    assert_eq!(
        row.get::<Value, _>("scope")["sandboxBindingId"],
        json!(native_binding)
    );
    let direct_request = json!({"scope":shared_scope,"hostedBroker":false,"callId":Uuid::new_v4(),
        "requestHash":"c".repeat(64),"provider":"openai.responses","modelId":"gpt-shared",
        "inputBytes":500,"requestedOutputTokens":100});
    let mut oversized = direct_request.clone();
    oversized["callId"] = json!(Uuid::new_v4());
    oversized["inputBytes"] = json!(1_048_576);
    let refused = budgets::try_execute(&state, "budget.reserve", &oversized)
        .await
        .unwrap_err();
    crate::model_access::smoke::assert_refused(refused, "model_request_too_large").await;
    let direct = budgets::try_execute(&state, "budget.reserve", &direct_request)
        .await?
        .unwrap();
    assert!(direct.get("callPermit").is_none());
    let direct_tenant: String =
        sqlx::query_scalar("SELECT tenant_id FROM provider_model_calls WHERE id=$1")
            .bind(direct_request["callId"].as_str().unwrap().parse::<Uuid>()?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(direct_tenant, registry_tenant);
    let source = Credentials {
        tenant: registry_tenant.into(),
        name,
        calls: AtomicUsize::new(0),
        revoke: None,
        delay: false,
    };
    assert_eq!(
        export(&state, &row, &source, 300).await?.as_str(),
        "fixture-key"
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    sqlx::query("UPDATE model_call_permits SET tenant_id='foreign-admission' WHERE call_id=$1")
        .bind(row.get::<Uuid, _>("call_id"))
        .execute(&pool)
        .await?;
    let foreign_permit = sqlx::query("SELECT * FROM model_call_permits WHERE call_id=$1")
        .bind(row.get::<Uuid, _>("call_id"))
        .fetch_one(&pool)
        .await?;
    assert!(export(&state, &foreign_permit, &source, 300).await.is_err());
    sqlx::query("UPDATE model_call_permits SET tenant_id=$2 WHERE call_id=$1")
        .bind(row.get::<Uuid, _>("call_id"))
        .bind(&cfg.tenant)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE provider_connections SET tenant_id='foreign-registry' WHERE id=$1")
        .bind(provider)
        .execute(&pool)
        .await?;
    assert!(export(&state, &row, &source, 300).await.is_err());
    sqlx::query("UPDATE provider_connections SET tenant_id=$2 WHERE id=$1")
        .bind(provider)
        .bind(registry_tenant)
        .execute(&pool)
        .await?;
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "foreign-registry");
    }
    assert!(export(&state, &row, &source, 300).await.is_err());
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", registry_tenant);
    }
    assert_eq!(
        source.calls.load(Ordering::SeqCst),
        1,
        "foreign namespaces never reach credential export"
    );
    let delayed = Credentials {
        tenant: registry_tenant.into(),
        name: source.name.clone(),
        calls: AtomicUsize::new(0),
        revoke: None,
        delay: true,
    };
    let started = std::time::Instant::now();
    assert!(export(&state, &row, &delayed, 300).await.is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    let claim = json!({"tenant_id":cfg.tenant,"permit":receipt["callPermit"],"route":"openrouter.chat",
        "model_id":"particle-ai/particle-1","wire_sha256":"b".repeat(64),"input_bytes":600,"max_output_tokens":100});
    let mut foreign_claim = claim.clone();
    foreign_claim["tenant_id"] = json!(registry_tenant);
    assert_eq!(
        http(
            &app,
            "/internal/models/claim",
            foreign_claim,
            Some("isolated-broker-authority-not-a-production-secret"),
            "",
            ""
        )
        .await
        .status(),
        axum::http::StatusCode::FORBIDDEN
    );
    // An unavailable export leaves the permit unclaimed, so no late claim response
    // strands a live lease or leaks a usable credential.
    let response = http(
        &app,
        "/internal/models/claim",
        claim.clone(),
        Some("isolated-broker-authority-not-a-production-secret"),
        "",
        "",
    )
    .await;
    assert_eq!(
        response.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let response = http(
        &app,
        "/internal/models/claim",
        claim.clone(),
        Some("isolated-broker-authority-not-a-production-secret"),
        "",
        "",
    )
    .await;
    assert_eq!(
        response.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let pending: Option<Uuid> =
        sqlx::query_scalar("SELECT lease_id FROM model_call_permits WHERE call_id=$1")
            .bind(row.get::<Uuid, _>("call_id"))
            .fetch_one(&pool)
            .await?;
    assert!(pending.is_none());
    // Simulate the durable binding after a successful claim for the watchdog checks.
    let lease = broker_claim(&pool, row.get::<Uuid, _>("call_id"), 600).await?;
    assert_eq!(
        http(
            &app,
            "/internal/models/claim",
            claim,
            Some("isolated-broker-authority-not-a-production-secret"),
            "",
            ""
        )
        .await
        .status(),
        axum::http::StatusCode::FORBIDDEN,
        "a claimed permit cannot be replayed"
    );
    let binding = json!({"tenant_id":cfg.tenant,"call_id":row.get::<Uuid, _>("call_id"),"lease_id":lease,"connection_id":provider,"connection_revision":1});
    assert_eq!(
        http(
            &app,
            "/internal/models/authorize",
            binding.clone(),
            Some("isolated-broker-authority-not-a-production-secret"),
            "",
            ""
        )
        .await
        .status(),
        axum::http::StatusCode::OK
    );
    let during_refresh = Credentials {
        tenant: registry_tenant.into(),
        name: source.name.clone(),
        calls: AtomicUsize::new(0),
        revoke: Some(pool.clone()),
        delay: false,
    };
    assert!(
        export(&state, &row, &during_refresh, 300).await.is_err(),
        "revocation during refresh prevents key release"
    );
    assert_eq!(during_refresh.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        http(
            &app,
            "/internal/models/authorize",
            binding,
            Some("isolated-broker-authority-not-a-production-secret"),
            "",
            ""
        )
        .await
        .status(),
        axum::http::StatusCode::FORBIDDEN
    );

    assert!(export(&state, &row, &source, 300).await.is_err());
    assert_eq!(
        source.calls.load(Ordering::SeqCst),
        1,
        "revocation checked before credential source"
    );
    let mut retry = request.clone();
    retry["callId"] = json!(Uuid::new_v4());
    assert!(
        budgets::try_execute(&state, "budget.reserve", &retry)
            .await
            .is_err()
    );
    // Removing settings restores the installation model through the same signed route.
    sqlx::query("DELETE FROM provider_model_defaults")
        .execute(&pool)
        .await?;
    let vertex = Uuid::new_v4();
    let installed = crate::model_access::vertex::from_env()?.unwrap();
    sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,authorized_by,is_default) VALUES($1,$2,$3,'google.vertex.chat','platform','Installed model','active',$4,$5,true)")
        .bind(vertex).bind(org).bind(&cfg.tenant)
        .bind(serde_json::to_value(&installed.binding)?).bind(actor).execute(&pool).await?;
    let mut fallback = request;
    fallback["callId"] = json!(Uuid::new_v4());
    fallback["provider"] = json!("google.vertex.chat");
    fallback["modelId"] = json!("gemini-4-argon");
    fallback["scope"]
        .as_object_mut()
        .unwrap()
        .remove("rootSessionId");
    let response = native_reserve(&state, &identity, native_binding, &scope, fallback).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(body(response).await["connectionId"], json!(vertex));
    Ok(())
}

// A real workspace principal, issued token and generation key exercise native_operation.
async fn native_workspace(
    state: &AppState,
    identity: &crate::identity_fixture::Fixture,
    scope: &Value,
) -> anyhow::Result<Uuid> {
    let org: Uuid = serde_json::from_value(scope["organizationId"].clone())?;
    let actor: Uuid = serde_json::from_value(scope["actorId"].clone())?;
    let conversation: Uuid = serde_json::from_value(scope["conversationId"].clone())?;
    let project = Uuid::new_v4();
    let principal = Uuid::new_v4();
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Chief native model','chief-native-model')")
        .bind(project).bind(org).execute(&state.pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&state.pool).await?;
    sqlx::query("UPDATE agent_conversations SET project_id=$2 WHERE id=$1")
        .bind(conversation)
        .bind(project)
        .execute(&state.pool)
        .await?;
    sqlx::query("INSERT INTO agent_principals(id,org_id,project_id,resource_id,kind,issuer,subject,state) VALUES($1,$2,$3,$3,'discovery',$4,'chief-native-model','active')")
        .bind(principal).bind(org).bind(project).bind(identity.issuer()).execute(&state.pool).await?;
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,agent_principal_id) VALUES($1,$2,'active',1,$3)")
        .bind(project).bind(org).bind(principal).execute(&state.pool).await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'fixture','fixture','http://127.0.0.1:1/')")
        .bind(binding).bind(project).execute(&state.pool).await?;
    Ok(binding)
}

async fn native_reserve(
    state: &AppState,
    identity: &crate::identity_fixture::Fixture,
    binding: Uuid,
    scope: &Value,
    arguments: Value,
) -> axum::response::Response {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let token = identity.token("chief-native-model");
    crate::identity_fixture::bind_token(&state.pool, &token, binding)
        .await
        .unwrap();
    let key = crate::team_work::workspace::binding_key(
        &studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET").unwrap(),
        binding,
    )
    .unwrap();
    let claims = json!({"iss":"adam","aud":"studio-tools","iat":chrono::Utc::now().timestamp(),
        "organization_id":scope["organizationId"],"actor_id":scope["actorId"],
        "conversation_id":scope["conversationId"],"session_id":scope["sessionId"]});
    let proof =
        crate::identity_fixture::proof_as(&claims, key.as_bytes(), "chief-native-model").unwrap();
    crate::intelligence::router()
        .with_state(state.clone())
        .oneshot(
            Request::post(format!(
                "/internal/agent/conversations/{}/operations",
                scope["conversationId"].as_str().unwrap()
            ))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .header("x-adam-tool-assertion", proof)
            .header(
                crate::team_work::minion::BINDING_HEADER,
                binding.to_string(),
            )
            .body(Body::from(
                json!({"capability":"budget.reserve","arguments":arguments}).to_string(),
            ))
            .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_cancelled_openrouter_call_leaves_room_for_the_next_call() -> anyhow::Result<()> {
    let scratch =
        studio_db::test_util::TestSchema::create("openrouter_reservation_share", 8).await?;
    let result = cancelled_openrouter_call(scratch.pool()).await;
    scratch.drop().await?;
    result
}

// #443's incident for a personal OpenRouter call: a call that was claimed and then
// reported cancelled keeps its reservation until its deadline, and the next calls in the
// same conversation are admitted with the same reservation, past the hourly 64 KiB.
async fn cancelled_openrouter_call(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let mut cfg = crate::model_access::smoke::config();
    cfg.policy.max_output_bytes = 65_536;
    cfg.policy.aggregate.max_output_bytes = 131_072;
    let registry_tenant = "provider-registry-fixture";
    hosted_openrouter_env(&cfg, registry_tenant)?;
    let (state, app, _, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (provider, _) = personal_openrouter(&pool, registry_tenant, actor).await?;
    // What each call's tokens can produce: 16 KiB and 1,024 bytes a token.
    for (tokens, each) in [(100, 118_784), (50, 67_584)] {
        let scope = conversation(&state, actor, org).await?;
        sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
            .bind(serde_json::from_value::<Uuid>(
                scope["conversationId"].clone(),
            )?)
            .execute(&pool)
            .await?;
        let (call, lease, first) = reserve_and_claim(&state, &pool, &scope, tokens).await?;
        // The stream was cancelled after relaying 1,000 bytes.
        let cancelled = json!({"tenant_id":cfg.tenant,"call_id":call,"lease_id":lease,
            "connection_id":provider,"connection_revision":1,"outcome":"cancelled","output_bytes":1000});
        assert_eq!(
            http(
                &app,
                "/internal/models/complete",
                cancelled,
                Some(BROKER_AUTHORITY),
                "",
                ""
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        let (_, _, second) = reserve_and_claim(&state, &pool, &scope, tokens).await?;
        let (_, _, last) = reserve_and_claim(&state, &pool, &scope, tokens).await?;
        assert_eq!([first, second, last], [each, each, each], "{tokens} tokens");
    }
    Ok(())
}

const BROKER_AUTHORITY: &str = "isolated-broker-authority-not-a-production-secret";

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_openrouter_retries_and_empty_failures_count_like_any_hosted_call()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("openrouter_retries", 8).await?;
    let result = openrouter_retries(scratch.pool()).await;
    scratch.drop().await?;
    result
}

// A personal OpenRouter call's rows carry `provider_connection_id`, and retries and
// receipts treat them as any hosted call: five attempts of one request hold one
// reservation, and that call, claimed and settled `failed` with no output byte, counts
// nothing.
async fn openrouter_retries(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let cfg = crate::model_access::smoke::config();
    let registry_tenant = "provider-registry-fixture";
    hosted_openrouter_env(&cfg, registry_tenant)?;
    let (state, app, _, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (provider, _) = personal_openrouter(&pool, registry_tenant, actor).await?;
    let scope = conversation(&state, actor, org).await?;
    let conversation_id: Uuid = serde_json::from_value(scope["conversationId"].clone())?;
    sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
        .bind(conversation_id)
        .execute(&pool)
        .await?;
    let mut call = Uuid::nil();
    for _ in 0..5 {
        let request = json!({"scope":scope,"hostedBroker":true,"callId":Uuid::new_v4(),
            "requestHash":"a".repeat(64),"provider":"openrouter.chat","modelId":"particle-ai/particle-1",
            "inputBytes":500,"requestedOutputTokens":100});
        let receipt = budgets::try_execute(&state, "budget.reserve", &request)
            .await?
            .unwrap();
        call = serde_json::from_value(receipt["callId"].clone())?;
    }
    let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT call_id,provider_connection_id FROM model_call_permits WHERE conversation_id=$1",
    )
    .bind(conversation_id)
    .fetch_all(&pool)
    .await?;
    assert_eq!(rows, vec![(call, Some(provider))]);
    assert_eq!(
        crate::model_access::smoke::window_usage(&pool, &scope)
            .await?
            .0,
        1
    );
    let lease = broker_claim(&pool, call, 500).await?;
    let failed = json!({"tenant_id":cfg.tenant,"call_id":call,"lease_id":lease,
        "connection_id":provider,"connection_revision":1,"outcome":"failed","output_bytes":0});
    assert_eq!(
        http(
            &app,
            "/internal/models/complete",
            failed,
            Some(BROKER_AUTHORITY),
            "",
            ""
        )
        .await
        .status(),
        axum::http::StatusCode::OK
    );
    assert_eq!(
        crate::model_access::smoke::window_usage(&pool, &scope).await?,
        (0, 0, 0)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_direct_admission_counts_a_window_as_the_hosted_path_does() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("direct_admission_usage", 8).await?;
    let result = direct_after_free_failures(scratch.pool()).await;
    scratch.drop().await?;
    result
}

// One conversation window, two admissions: four hosted calls that the broker settled
// `failed` with no output byte count nothing, and both paths then count the same one call.
async fn direct_after_free_failures(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let cfg = crate::model_access::smoke::config();
    let registry_tenant = "provider-registry-fixture";
    hosted_openrouter_env(&cfg, registry_tenant)?;
    let (state, app, _, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (provider, _) = personal_openrouter(&pool, registry_tenant, actor).await?;
    let scope = conversation(&state, actor, org).await?;
    sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
        .bind(serde_json::from_value::<Uuid>(
            scope["conversationId"].clone(),
        )?)
        .execute(&pool)
        .await?;
    let request = |hash: char, hosted: bool| {
        let mut args = json!({"scope":scope,"callId":Uuid::new_v4(),
            "requestHash":hash.to_string().repeat(64),"provider":"openrouter.chat",
            "modelId":"particle-ai/particle-1","inputBytes":500,"requestedOutputTokens":100});
        if hosted {
            args["hostedBroker"] = json!(true);
        }
        args
    };
    for hash in ['a', 'b', 'c', 'd'] {
        let receipt = budgets::try_execute(&state, "budget.reserve", &request(hash, true))
            .await?
            .unwrap();
        let call: Uuid = serde_json::from_value(receipt["callId"].clone())?;
        let lease = broker_claim(&pool, call, 500).await?;
        let failed = json!({"tenant_id":cfg.tenant,"call_id":call,"lease_id":lease,
            "connection_id":provider,"connection_revision":1,"outcome":"failed","output_bytes":0});
        let settled = http(
            &app,
            "/internal/models/complete",
            failed,
            Some(BROKER_AUTHORITY),
            "",
            "",
        )
        .await;
        assert_eq!(settled.status(), axum::http::StatusCode::OK);
    }
    assert_eq!(
        crate::model_access::smoke::window_usage(&pool, &scope).await?,
        (0, 0, 0)
    );
    let direct = budgets::try_execute(&state, "budget.reserve", &request('e', false))
        .await?
        .unwrap();
    let output = direct["outputBytes"].as_i64().unwrap();
    assert_eq!(
        crate::model_access::smoke::window_usage(&pool, &scope).await?,
        (1, 500, output)
    );
    Ok(())
}

/// Writes the columns `permits::claim` writes for a broker's claim of `wire` bytes, without
/// the claim's validation, room check or per-call ceiling, so it proves nothing about
/// OpenRouter top-ups. These tests cannot run the real claim of a personal provider's call:
/// it exports that provider's credential through the operator's credential service, which
/// a test has none of.
async fn broker_claim(pool: &sqlx::PgPool, call: Uuid, wire: i64) -> anyhow::Result<Uuid> {
    let lease = Uuid::new_v4();
    sqlx::query("UPDATE model_call_permits SET lease_id=$2,claimed_at=now(),wire_sha256=repeat('b',64),wire_input_bytes=$3,input_reserved=GREATEST(input_reserved,$3) WHERE call_id=$1")
        .bind(call)
        .bind(lease)
        .bind(wire)
        .execute(pool)
        .await?;
    Ok(lease)
}

/// Hosted transport through the broker, with personal providers resolved per call.
fn hosted_openrouter_env(
    cfg: &crate::model_access::config::Config,
    registry_tenant: &str,
) -> anyhow::Result<()> {
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", registry_tenant);
        std::env::set_var(
            "STUDIO_PROVIDER_CREDENTIALS_CONFIG",
            "/fixture/operator-config",
        );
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
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", BROKER_AUTHORITY);
        std::env::set_var("STUDIO_VERTEX_TRANSPORT", "broker");
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "isolated-native-authority-not-a-production-secret",
        );
        std::env::remove_var("STUDIO_MODEL_BROKER_AUTHORITY");
        std::env::remove_var("STUDIO_MODEL_INTERACTIVE_POLICY_JSON");
        std::env::remove_var("STUDIO_MODEL_TENANT_ID");
        std::env::set_var(
            "STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON",
            serde_json::to_string(&cfg.policy)?,
        );
    }
    Ok(())
}

/// The actor's personal OpenRouter connection, selected as their System model.
async fn personal_openrouter(
    pool: &sqlx::PgPool,
    registry_tenant: &str,
    actor: Uuid,
) -> anyhow::Result<(Uuid, String)> {
    let provider = Uuid::new_v4();
    let name = system_provider_library::connection_name(&provider.simple().to_string());
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,$2,'openrouter','api-key','openrouter','personal',$3,$3,'Mine',$4,$5,'active',true)")
        .bind(provider).bind(registry_tenant).bind(actor).bind(&name).bind(system_provider_library::profile_name(&provider.simple().to_string())).execute(pool).await?;
    sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES($1,'personal',$2,'system',$3,'particle-ai/particle-1',$2)")
        .bind(registry_tenant).bind(actor).bind(provider).execute(pool).await?;
    Ok((provider, name))
}

/// Reserve one personal OpenRouter call and claim it, as the broker does on send: the
/// claim records the wire bytes, which then count in place of the reservation.
/// Returns the call, its lease and its reserved output bytes.
async fn reserve_and_claim(
    state: &AppState,
    pool: &sqlx::PgPool,
    scope: &Value,
    tokens: i64,
) -> anyhow::Result<(Uuid, Uuid, i64)> {
    let request = json!({"scope":scope,"hostedBroker":true,"callId":Uuid::new_v4(),
        "requestHash":"a".repeat(64),"provider":"openrouter.chat","modelId":"particle-ai/particle-1",
        "inputBytes":500,"requestedOutputTokens":tokens});
    let receipt = budgets::try_execute(state, "budget.reserve", &request)
        .await?
        .unwrap();
    let call: Uuid = serde_json::from_value(receipt["callId"].clone())?;
    let lease = broker_claim(pool, call, 600).await?;
    let output = receipt["outputBytes"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("reservation without outputBytes"))?;
    Ok((call, lease, output))
}

/// One personal OpenRouter conversation whose claims run for real: the credential export
/// answers from a fixture in place of the operator's credential service.
struct Claims {
    state: AppState,
    app: axum::Router,
    pool: sqlx::PgPool,
    tenant: String,
    scope: Value,
    provider: Uuid,
    name: String,
}
impl Claims {
    async fn new(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        studio_db::migrate(&pool).await?;
        let mut cfg = crate::model_access::smoke::config();
        // Room for a claimed call and a reservation beside it.
        cfg.policy.max_output_bytes = 65_536;
        cfg.policy.aggregate.max_output_bytes = 131_072;
        let registry_tenant = "provider-registry-fixture";
        hosted_openrouter_env(&cfg, registry_tenant)?;
        let (state, app, _, session) = seed(pool.clone()).await?;
        let app = app.merge(router().with_state(state.clone()));
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let (provider, name) = personal_openrouter(&pool, registry_tenant, actor).await?;
        let scope = conversation(&state, actor, org).await?;
        sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
            .bind(serde_json::from_value::<Uuid>(
                scope["conversationId"].clone(),
            )?)
            .execute(&pool)
            .await?;
        let claims = Self {
            state,
            app,
            pool,
            tenant: cfg.tenant,
            scope,
            provider,
            name,
        };
        claims.export(false);
        Ok(claims)
    }
    /// The credential service the next claims export from: one that answers at once, or
    /// one that takes longer than the export allows (`slow`).
    fn export(&self, slow: bool) {
        let source: std::sync::Arc<dyn Source> = std::sync::Arc::new(Credentials {
            tenant: "provider-registry-fixture".into(),
            name: self.name.clone(),
            calls: AtomicUsize::new(0),
            revoke: None,
            delay: slow,
        });
        *credentials::TEST_SOURCE.lock().unwrap() = Some(source);
    }
    /// Reserves the conversation's one request, as each attempt of the agent's wait does:
    /// the same request hash with a new call id.
    async fn reserve(&self) -> anyhow::Result<Value> {
        self.reserve_request('a').await
    }
    /// Reserves the request whose hash repeats `hash`: another request of the conversation.
    async fn reserve_request(&self, hash: char) -> anyhow::Result<Value> {
        let request = json!({"scope":self.scope,"hostedBroker":true,"callId":Uuid::new_v4(),
            "requestHash":hash.to_string().repeat(64),"provider":"openrouter.chat","modelId":"particle-ai/particle-1",
            "inputBytes":500,"requestedOutputTokens":100});
        Ok(
            budgets::try_execute(&self.state, "budget.reserve", &request)
                .await?
                .unwrap(),
        )
    }
    /// The broker's claim of a reservation: the status and the body Studio answers.
    async fn claim(&self, receipt: &Value) -> (axum::http::StatusCode, Value) {
        let claim = json!({"tenant_id":self.tenant,"permit":receipt["callPermit"],"route":"openrouter.chat",
            "model_id":"particle-ai/particle-1","wire_sha256":"b".repeat(64),"input_bytes":600,"max_output_tokens":100});
        let response = http(
            &self.app,
            "/internal/models/claim",
            claim,
            Some(BROKER_AUTHORITY),
            "",
            "",
        )
        .await;
        (response.status(), body(response).await)
    }
    async fn claimed(&self, receipt: &Value) -> anyhow::Result<bool> {
        let lease: Option<Uuid> =
            sqlx::query_scalar("SELECT lease_id FROM model_call_permits WHERE call_id=$1")
                .bind(serde_json::from_value::<Uuid>(receipt["callId"].clone())?)
                .fetch_one(&self.pool)
                .await?;
        Ok(lease.is_some())
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_call_whose_first_claim_ran_out_of_export_time_is_claimed_on_its_retry()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("claim_after_slow_export", 8).await?;
    let result = claim_after_slow_export(scratch.pool()).await;
    scratch.drop().await?;
    result
}

// Foundry, 18 November 2026: Studio answered a claim 503 after 3 s (the credential export
// ran out of time), the agent reserved the same request again 250 ms later, and the broker
// refused that second call with 403. Studio does not refuse it: the retry replaces the
// unclaimed reservation and its claim gets a lease.
async fn claim_after_slow_export(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::http::StatusCode;
    let logs = Logged::default();
    let writer = logs.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let claims = Claims::new(pool.clone()).await?;
    claims.export(true);
    let first = claims.reserve().await?;
    // The agent names a failure of this call as the person's own, not the team's.
    assert_eq!(first["personalConnection"], true);
    assert_eq!(first["personalModel"], true);
    assert_eq!(
        claims.claim(&first).await.0,
        StatusCode::SERVICE_UNAVAILABLE,
        "a slow export leaves the permit unclaimed"
    );
    let said = logs.lines("a saved provider key cannot be read");
    assert_eq!(said.len(), 1, "a 503 for an unreadable key says why once");
    assert!(
        said[0].contains(r#"step="ask_key_source" code="provider_key_timeout""#),
        "{said:?}"
    );
    claims.export(false);
    let retry = claims.reserve().await?;
    let (status, lease) = claims.claim(&retry).await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    assert_eq!(lease["call_id"], retry["callId"]);
    assert_eq!(lease["provider_credential"], "fixture-key");
    // The same when the export was dropped part way: its 3 s ran out while a read of the
    // provider's row waited for a lock, as on a busy database.
    let held = claims.reserve().await?;
    let mut blocker = pool.begin().await?;
    sqlx::query("SELECT 1 FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(claims.provider)
        .execute(&mut *blocker)
        .await?;
    let started = std::time::Instant::now();
    assert_eq!(claims.claim(&held).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(started.elapsed() >= std::time::Duration::from_secs(3));
    blocker.commit().await?;
    let retry = claims.reserve().await?;
    let (status, lease) = claims.claim(&retry).await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    assert_eq!(lease["call_id"], retry["callId"]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_claim_that_cannot_finish_before_the_broker_gives_up_is_not_taken()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("claim_deadline", 8).await?;
    let result = claim_deadline(scratch.pool()).await;
    scratch.drop().await?;
    result
}

// The broker waits 5 s for a claim and then refuses the call with its own 403, which the
// agent does not wait out. A claim that waits longer than that for a budget row (here the
// instance window's, held as another call's slow reservation holds it) must answer 503 in
// time and leave the permit unclaimed, so the agent's wait reserves and claims again.
async fn claim_deadline(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::http::StatusCode;
    let logs = Logged::default();
    let writer = logs.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let claims = Claims::new(pool.clone()).await?;
    let first = claims.reserve().await?;
    let mut blocker = pool.begin().await?;
    sqlx::query("SELECT id FROM model_aggregate_budgets FOR UPDATE")
        .execute(&mut *blocker)
        .await?;
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        blocker.commit().await
    });
    let started = std::time::Instant::now();
    let (status, answer) = claims.claim(&first).await;
    let waited = started.elapsed();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert!(
        waited < std::time::Duration::from_secs(5),
        "Studio answered after {waited:?}, when the broker had already refused the call"
    );
    release.await??;
    assert!(
        !claims.claimed(&first).await?,
        "a claim Studio answered 503 never takes its lease afterwards"
    );
    // Studio's request log says nothing for a 503 it chose or for a 4xx, and the broker
    // answers a refusal with its own 403, so each gets one line that names where it stopped.
    let gave_up = logs.lines("hosted model claim not taken in time");
    assert_eq!(gave_up.len(), 1, "{gave_up:#?}");
    assert!(
        gave_up[0].contains(" WARN ") && gave_up[0].contains("lock the budget windows"),
        "{gave_up:#?}"
    );
    let retry = claims.reserve().await?;
    let (status, lease) = claims.claim(&retry).await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    assert_eq!(lease["call_id"], retry["callId"]);
    assert!(logs.lines("hosted model claim refused").is_empty());
    assert_eq!(claims.claim(&retry).await.0, StatusCode::FORBIDDEN);
    let refused = logs.lines("hosted model claim refused");
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert!(
        refused[0].contains(" WARN ") && refused[0].contains("permit already claimed"),
        "{refused:#?}"
    );
    Ok(())
}

/// What Studio logged on this thread.
#[derive(Clone, Default)]
struct Logged(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logged {
    fn lines(&self, message: &str) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains(message))
            .map(str::to_owned)
            .collect()
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_reservation_and_a_claim_wait_for_no_second_connection() -> anyhow::Result<()> {
    // A pool of one connection: a request that opens its transaction and then reads through
    // the pool waits for a connection that only its own transaction can give back.
    let scratch = studio_db::test_util::TestSchema::create("admission_one_connection", 1).await?;
    let result = one_connection(scratch.pool()).await;
    scratch.drop().await?;
    result
}

// Foundry, 18 November 2026: `budget.reserve` took 5-7 s and Studio's database had sessions
// `idle in transaction`. A reservation and a claim held the organization row and the budget
// rows while they read the model selection through other connections of the pool, so under
// a few calls at once each held a connection, and the rows every other call needs, while it
// waited for another connection.
async fn one_connection(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::http::StatusCode;
    let claims = Claims::new(pool).await?;
    let limit = std::time::Duration::from_secs(10);
    let waited = |what: &'static str| {
        move |_| anyhow::anyhow!("{what} held its connection and waited for a second one")
    };
    // Three calls of one conversation at once.
    let reserved = tokio::time::timeout(limit, async {
        tokio::try_join!(
            claims.reserve_request('a'),
            claims.reserve_request('b'),
            claims.reserve_request('c'),
        )
    })
    .await
    .map_err(waited("a reservation"))??;
    let (first, second, third) = (&reserved.0, &reserved.1, &reserved.2);
    let leases = tokio::time::timeout(limit, async {
        tokio::join!(
            claims.claim(first),
            claims.claim(second),
            claims.claim(third)
        )
    })
    .await
    .map_err(waited("a claim"))?;
    for (status, lease) in [leases.0, leases.1, leases.2] {
        assert_eq!(status, StatusCode::OK, "{lease}");
    }
    Ok(())
}

/// The credential export as a claim runs it: the claim resolves the call's scope first.
async fn export(
    state: &AppState,
    row: &sqlx::postgres::PgRow,
    source: &dyn system_sandbox_credential_relay::Source,
    lifetime: u64,
) -> crate::error::AppResult<zeroize::Zeroizing<String>> {
    let (_, context) =
        crate::intelligence::budgets::scoped(state, &row.get::<Value, _>("scope")).await?;
    credentials::from_source(state, &context, row, source, lifetime).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_source_exports_current_key_to_broker() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("hosted_credential_source", 8).await?;
    let result = hosted_source_claim(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn hosted_source_claim(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::http::StatusCode;
    let claims = Claims::new(pool.clone()).await?;
    let holder = system_sandbox_access::test_util::ProviderHolder::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let router = holder.router();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    sqlx::query("UPDATE provider_connections SET tenant_id='tenant' WHERE id=$1")
        .bind(claims.provider)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE provider_model_defaults SET tenant_id='tenant' WHERE connection_id=$1")
        .bind(claims.provider)
        .execute(&pool)
        .await?;
    *credentials::TEST_SOURCE.lock().unwrap() = None;
    unsafe {
        std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_CONFIG");
        std::env::set_var("STUDIO_PROVIDER_CREDENTIALS_SOURCE", "sandbox-access");
        std::env::set_var("STUDIO_SANDBOX_ACCESS_URL", origin);
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "tenant");
        std::env::set_var("SYSTEM_SERVICE_IDENTITY_FILE", holder.identity_file());
    }
    assert!(credential_source::available());
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let upstream_url = format!("http://{}/api/v1/chat/completions", upstream.local_addr()?);
    let upstream_app = axum::Router::new().route("/api/v1/chat/completions", axum::routing::post(|headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| async move {
        let key = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default();
        assert!(matches!(key, "Bearer local-test-key-first" | "Bearer local-test-key-rotated"));
        assert_eq!(body["model"], "particle-ai/particle-1");
        ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], "data: {\"choices\":[{\"delta\":{\"content\":\"Local provider reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
    }));
    let upstream_server =
        tokio::spawn(async move { axum::serve(upstream, upstream_app).await.unwrap() });
    for library in ["openrouter", "openai", "anthropic"] {
        assert!(selection::hosted_provider_unusable_reason(library)?.is_none());
    }
    for (index, key) in ["local-test-key-first", "local-test-key-rotated"]
        .into_iter()
        .enumerate()
    {
        holder.save(&claims.name, "OPENROUTER_API_KEY", key).await;
        let receipt = claims.reserve().await?;
        assert!(receipt.get("provider_credential").is_none());
        let started = std::time::Instant::now();
        let (status, lease) = claims.claim(&receipt).await;
        assert_eq!(status, StatusCode::OK, "claim refused: {status}");
        assert_eq!(lease["provider_credential"], key);
        // The host receives the lease key; the sandbox's permit above contains none.
        // Exercise the provider request against a local OpenRouter-shaped endpoint.
        // This is a transport stub, not a real OpenRouter/Chief qualification.
        let reply = reqwest::Client::new().post(&upstream_url)
            .bearer_auth(lease["provider_credential"].as_str().unwrap())
            .json(&json!({"model":"particle-ai/particle-1","messages":[{"role":"user","content":"Reply"}],"stream":true}))
            .send().await?;
        assert_eq!(reply.status(), StatusCode::OK);
        assert!(reply.text().await?.contains("Local provider reply"));
        println!(
            "local OpenRouter-shaped stub: authenticated request and streamed reply verified; no live provider called"
        );
        assert_eq!(
            super::saved_openrouter::export_named("tenant", &claims.name)
                .await?
                .as_str(),
            key
        );
        println!(
            "hosted Studio -> authenticated Access -> primary gateway -> broker claim: round={index}, status={status}, elapsed_ms={:.3}, current key verified (value omitted)",
            started.elapsed().as_secs_f64() * 1000.0
        );
        let completed = http(&claims.app, "/internal/models/complete", json!({
            "tenant_id":claims.tenant,"call_id":lease["call_id"],"lease_id":lease["lease_id"],
            "connection_id":claims.provider,"connection_revision":1,"outcome":"completed","output_bytes":12,"input_tokens":4,"output_tokens":2
        }), Some(BROKER_AUTHORITY), "", "").await;
        assert_eq!(completed.status(), StatusCode::OK);
    }
    // The access service refuses a name that is no saved connection: the code says so, and
    // does not call it an outage.
    let refused = super::saved_openrouter::export_named("tenant", "not-a-connection").await;
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .ends_with("provider_key_invalid_argument"),
        "a refusal is not an outage"
    );
    // Compare the existing Standalone source with the new hosted source against the
    // same gateway. Repeated resolution also proves that the transport carries no key cache.
    for hosted in [false, true] {
        unsafe {
            std::env::set_var(
                "STUDIO_PROVIDER_CREDENTIALS_CONFIG",
                holder.primary_config(),
            );
            if hosted {
                std::env::set_var("STUDIO_PROVIDER_CREDENTIALS_SOURCE", "sandbox-access");
            } else {
                std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_SOURCE");
            }
        }
        let mut timings = Vec::new();
        for _ in 0..20 {
            let started = std::time::Instant::now();
            assert_eq!(
                super::saved_openrouter::export_named("tenant", &claims.name)
                    .await?
                    .as_str(),
                "local-test-key-rotated"
            );
            timings.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        timings.sort_by(f64::total_cmp);
        println!(
            "credential source: {}, 20 resolutions, p50_ms={:.3}, p95_ms={:.3}; values omitted",
            if hosted {
                "hosted Access"
            } else {
                "Standalone Primary"
            },
            timings[10],
            timings[18]
        );
    }
    unsafe {
        std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_SOURCE");
        std::env::remove_var("STUDIO_PROVIDER_CREDENTIALS_CONFIG");
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_URL");
    }
    assert!(!credential_source::available());
    upstream_server.abort();
    server.abort();
    Ok(())
}
