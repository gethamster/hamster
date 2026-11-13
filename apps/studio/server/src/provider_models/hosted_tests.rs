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
    crate::model_access::smoke::assert_refused(refused, "installation_model_budget_used").await;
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
// same conversation are still admitted. Run where the Vertex rule binds (100 tokens) and
// where a third of the window binds (50 tokens).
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
    // (requested tokens, each of the first two reservations, the third reservation)
    for (tokens, each, third) in [
        // The Vertex rule (16 KiB + 100 x 64 = 22,784) is more than a third of the 64 KiB
        // window (21,845), so each call reserves the Vertex rule and two fit in full.
        (100, 22_784, 65_536 - 2 * 22_784),
        // A third of the window (21,845) is between the Vertex rule (19,584) and the
        // framed need (16 KiB + 50 x 1024 = 67,584), so three calls fit in full.
        (50, 21_845, 21_845),
    ] {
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
        // The cancelled call still holds its whole reservation, not the 1,000 bytes it
        // relayed, so the third call gets only what the first two left.
        let (_, _, last) = reserve_and_claim(&state, &pool, &scope, tokens).await?;
        assert_eq!(
            [first, second, last],
            [each, each, third],
            "{tokens} tokens"
        );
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
// `failed` with no output byte use none of its four calls, so a direct-provider call is
// still admitted, and both paths then count the same one call.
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
