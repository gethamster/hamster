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
    let cfg = crate::model_access::smoke::config();
    let registry_tenant = "provider-registry-fixture";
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
        std::env::set_var(
            "STUDIO_VERTEX_BROKER_AUTHORITY",
            "isolated-broker-authority-not-a-production-secret",
        );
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
    let provider = Uuid::new_v4();
    let name = system_provider_library::connection_name(&provider.simple().to_string());
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,$2,'openrouter','api-key','openrouter','personal',$3,$3,'Mine',$4,$5,'active',true)")
        .bind(provider).bind(registry_tenant).bind(actor).bind(&name).bind(system_provider_library::profile_name(&provider.simple().to_string())).execute(&pool).await?;
    sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES($1,'personal',$2,'system',$3,'particle-ai/particle-1',$2)")
        .bind(registry_tenant).bind(actor).bind(provider).execute(&pool).await?;
    let (scoped, context) = crate::intelligence::budgets::scoped(&state, &scope).await?;
    let choice = selected(&scoped, &context, None).await?.unwrap();
    assert_eq!(choice.provider, "openrouter");
    assert_eq!(choice.model_id, "particle-ai/particle-1");
    let (shared, shared_context) =
        crate::intelligence::budgets::scoped(&state, &shared_scope).await?;
    assert!(
        selected(&shared, &shared_context, None).await?.is_none(),
        "shared conversation must not use personal choice"
    );
    sqlx::query("UPDATE agent_conversations SET isolated=true WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    assert!(
        selected(&scoped, &context, None).await?.is_none(),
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
        selected(&shared, &shared_context, None)
            .await?
            .unwrap()
            .connection_id,
        instance,
        "shared work inherits only the instance provider"
    );
    assert_eq!(
        selected(&scoped, &context, None)
            .await?
            .unwrap()
            .connection_id,
        provider,
        "personal Chief keeps the personal default ahead of the instance fallback"
    );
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
    let receipt = budgets::try_execute(&state, "budget.reserve", &request)
        .await?
        .unwrap();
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
    let direct_request = json!({"scope":shared_scope,"hostedBroker":false,"callId":Uuid::new_v4(),
        "requestHash":"c".repeat(64),"provider":"openai.responses","modelId":"gpt-shared",
        "inputBytes":500,"requestedOutputTokens":100});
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
        credentials::from_source(&state, &row, &source, 300)
            .await?
            .as_str(),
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
    assert!(
        credentials::from_source(&state, &foreign_permit, &source, 300)
            .await
            .is_err()
    );
    sqlx::query("UPDATE model_call_permits SET tenant_id=$2 WHERE call_id=$1")
        .bind(row.get::<Uuid, _>("call_id"))
        .bind(&cfg.tenant)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE provider_connections SET tenant_id='foreign-registry' WHERE id=$1")
        .bind(provider)
        .execute(&pool)
        .await?;
    assert!(
        credentials::from_source(&state, &row, &source, 300)
            .await
            .is_err()
    );
    sqlx::query("UPDATE provider_connections SET tenant_id=$2 WHERE id=$1")
        .bind(provider)
        .bind(registry_tenant)
        .execute(&pool)
        .await?;
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "foreign-registry");
    }
    assert!(
        credentials::from_source(&state, &row, &source, 300)
            .await
            .is_err()
    );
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
    assert!(
        credentials::from_source(&state, &row, &delayed, 300)
            .await
            .is_err()
    );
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
    let lease = Uuid::new_v4();
    sqlx::query("UPDATE model_call_permits SET lease_id=$2,claimed_at=now(),wire_sha256=repeat('b',64),wire_input_bytes=600 WHERE call_id=$1")
        .bind(row.get::<Uuid, _>("call_id"))
        .bind(lease)
        .execute(&pool)
        .await?;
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
        credentials::from_source(&state, &row, &during_refresh, 300)
            .await
            .is_err(),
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

    assert!(
        credentials::from_source(&state, &row, &source, 300)
            .await
            .is_err()
    );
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
    Ok(())
}
