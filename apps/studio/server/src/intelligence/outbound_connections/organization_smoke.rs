use super::*;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    routing::get,
};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; actual owning Pg/HTTP, synthetic native history, zero provider/model actions"]
async fn postgres_organization_outbound_admin_grant_cached_read_and_revoke() -> anyhow::Result<()> {
    use std::str::FromStr;
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = sqlx::PgPool::connect(&url).await?;
    let schema = format!("org_outbound_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect_with(
            sqlx::postgres::PgConnectOptions::from_str(&url)?
                .options([("search_path", schema.as_str())]),
        )
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}

struct Environment(Vec<(&'static str, Option<String>)>);
impl Environment {
    fn capture() -> Self {
        Self(
            [
                "FOUNDRY_OUTBOUND_PROVIDERS_JSON",
                "FOUNDRY_ADAM_SERVICE_SECRET",
                "FOUNDRY_ADAM_URL",
            ]
            .into_iter()
            .map(|key| (key, std::env::var(key).ok()))
            .collect(),
        )
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = Environment::capture();
    sqlx::migrate!().run(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "synthetic-org-outbound".into(),
            smoke_token: Some("synthetic-isolated-test-token".into()),
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
    };
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let carol = Uuid::new_v4();
    let source = Uuid::new_v4();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let unrelated = Uuid::new_v4();
    let history = Arc::new(Mutex::new(String::new()));
    let history_reader = history.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let runtime = format!("http://{}", listener.local_addr()?);
    let native = Router::new().route(
        "/eve/v1/session/org-first/stream",
        get(move || {
            let history = history_reader.clone();
            async move { history.lock().unwrap().clone() }
        }),
    );
    let native_task = tokio::spawn(async move {
        axum::serve(listener, native).await.unwrap();
    });
    let mut tx = pool.begin().await?;
    for actor in [alice, bob, carol] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Synthetic organization reader')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    for actor in [bob, carol] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
    }
    for (id, kind, creator) in [
        (source, "document", alice),
        (first, "conversation", bob),
        (second, "conversation", bob),
        (unrelated, "conversation", carol),
    ] {
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$2,$3,$4)")
            .bind(id)
            .bind(org)
            .bind(kind)
            .bind(creator)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, id, creator)
            .await?;
    }
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, source, bob)
        .await?;
    for (id, actor, sid, target) in [
        (first, bob, "org-first", Some(source)),
        (second, bob, "org-second", None),
        (unrelated, carol, "org-unrelated", None),
    ] {
        sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,adam_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision,thread_id) VALUES($1,$2,$3,$4,$5,'system-agent','synthetic','system',$6,'fixture',$7)")
            .bind(id).bind(org).bind(actor).bind(Uuid::new_v4().to_string()).bind(sid).bind(&runtime).bind(target).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    sqlx::query("UPDATE users SET name=$2 WHERE id=$1")
        .bind(bob)
        .bind("Bob <script>private</script>")
        .execute(&pool)
        .await?;
    let mut ctx = super::super::browser_context(&state, bob, org, Some(source)).await?;
    ctx.conversation_id = Some(first);
    assert!(
        ctx.audience.contains(&alice)
            && ctx.audience.contains(&bob)
            && !ctx.audience.contains(&carol)
    );
    assert!(
        state
            .authz
            .check(bob, org, org, "manage_org")
            .await
            .is_err()
    );
    let provider = json!({"id":"org-synthetic","label":"Organization synthetic research","organizationId":org,"resourceId":source,"resourceUrl":"http://127.0.0.1:17514/resource","authorizationOrigin":"http://127.0.0.1:17514","readUrl":"http://127.0.0.1:17514/read","synthetic":true,"ownership":"organization"});
    unsafe {
        std::env::set_var(
            "FOUNDRY_OUTBOUND_PROVIDERS_JSON",
            json!([provider]).to_string(),
        );
        std::env::set_var(
            "FOUNDRY_ADAM_SERVICE_SECRET",
            Uuid::new_v4().to_string().repeat(2),
        );
        std::env::set_var("FOUNDRY_ADAM_URL", &runtime);
    }
    let args = json!({"operationId":Uuid::new_v4().to_string(),"providerId":"org-synthetic"});
    let (status, initial) = native_call(&state, &ctx, "outbound.prepare", args.clone()).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "signed actual context must admit an organization source for authorized shared audience"
    );
    assert_eq!(
        execute(&state, &ctx, "outbound.prepare", args).await?,
        initial
    );
    let id = c::id(&initial, "id")?;
    let connection = c::id(&initial, "organizationConnectionId")?;
    assert_eq!(initial["ownership"], "organization");
    assert_eq!(initial["credentialOwnerId"], json!(org));
    assert_eq!(
        initial["credentialScope"],
        format!("outbound-org-{connection}")
    );
    assert!(
        execute(
            &state,
            &ctx,
            "outbound.guard",
            json!({"bindingId":id,"phase":"use"})
        )
        .await
        .is_err()
    );
    let scope = format!("outbound-{id}");
    let callback =
        format!("{runtime}/eve/v1/connections/{scope}/callback/native-attempt/synthetic-hook");
    execute(&state,&ctx,"outbound.challenge",json!({"bindingId":id,"authorizationUrl":"http://127.0.0.1:17514/authorize?state=synthetic_state_value_with_32_characters","callbackUrl":callback})).await?;
    let tokens = [("a".repeat(43), alice), ("b".repeat(43), bob)];
    for (token, actor) in &tokens {
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')").bind(Uuid::new_v4()).bind(actor).bind(format!("{:x}",Sha256::digest(token.as_bytes()))).execute(&pool).await?;
    }
    let app = crate::router(state.clone());
    let (_, admin_page) = browser_get(&app, id, &tokens[0].0).await?;
    assert!(
        admin_page.contains("Organization-owned read access")
            && admin_page.contains("Bob &lt;script&gt;private&lt;/script&gt;")
            && admin_page.contains("Expires")
    );
    assert!(
        !admin_page.contains("<script>private</script>")
            && !admin_page.contains("synthetic_state_value")
            && !admin_page.contains("synthetic-hook")
    );
    assert_eq!(
        browser_get(&app, id, &tokens[1].0).await?.0,
        StatusCode::FORBIDDEN
    );
    let response = json!({"operationId":Uuid::new_v4().to_string(),"decision":"authorize"});
    assert_eq!(
        post(&app, id, &tokens[1].0, &response).await?.0,
        StatusCode::FORBIDDEN,
        "requester cannot grant organization credential use"
    );
    assert_eq!(
        post(&app, id, &tokens[0].0, &response).await?.0,
        StatusCode::CONFLICT,
        "captured challenge alone is not native commitment"
    );
    *history.lock().unwrap()=json!({"type":"authorization.required","meta":{"id":"org-native-auth-event"},"data":{"name":scope,"attemptId":"native-attempt","authorization":{"url":"private-provider-sign-in"},"webhookUrl":"private-native-hook"}}).to_string()+"\n";
    let approved = post(&app, id, &tokens[0].0, &response).await?;
    assert_eq!(approved.0, StatusCode::OK);
    assert!(!approved.1.to_string().contains("private-native-hook"));
    assert_eq!(
        post(&app, id, &tokens[0].0, &response).await?.0,
        StatusCode::OK
    );
    let grant:(String,Uuid)=sqlx::query_as("SELECT state,authorized_by FROM intelligence_organization_outbound_connections WHERE id=$1").bind(connection).fetch_one(&pool).await?;
    assert_eq!(grant, ("approved".into(), alice));
    assert!(sqlx::query("UPDATE intelligence_organization_outbound_connections SET audience=ARRAY[$2]::uuid[] WHERE id=$1").bind(connection).bind(carol).execute(&pool).await.is_err(),"approved scope cannot be widened or replaced");
    assert_eq!(
        execute(
            &state,
            &ctx,
            "outbound.resume",
            json!({"bindingId":id,"attemptId":"native-attempt","callbackUrl":callback})
        )
        .await?["id"],
        json!(id)
    );
    // Synthetic owning read evidence; this fixture does not claim a provider HTTP read.
    execute(
        &state,
        &ctx,
        "outbound.verified",
        json!({"bindingId":id,"contentDigest":"1".repeat(64)}),
    )
    .await?;
    let mut private = super::super::browser_context(&state, bob, org, None).await?;
    private.conversation_id = Some(second);
    let (status, cached) = native_call(
        &state,
        &private,
        "outbound.prepare",
        json!({"operationId":Uuid::new_v4().to_string(),"providerId":"org-synthetic"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let cached_id = c::id(&cached, "id")?;
    assert_eq!(cached["organizationConnectionId"], json!(connection));
    assert_eq!(cached["state"], "approved");
    assert_eq!(cached["verified"], false);
    // A seeded additional approved witness exercises deterministic least-scope selection.
    // It is not evidence of another human approval or provider exchange.
    let overlap = Uuid::new_v4();
    let overlap_binding = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO intelligence_organization_outbound_connections(id,org_id,initial_binding_id,provider_id,provider,provider_hash,source_id,actor_ids,audience,policy_revision,runtime_owner,requested_by,authorized_by,state,expires_at,responded_at) SELECT $2,org_id,$3,provider_id,provider,provider_hash,source_id,array_append(actor_ids,$4),array_append(audience,$4),policy_revision,runtime_owner,requested_by,authorized_by,state,expires_at,responded_at FROM intelligence_organization_outbound_connections WHERE id=$1")
        .bind(connection).bind(overlap).bind(overlap_binding).bind(carol).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO intelligence_outbound_connections(id,org_id,conversation_id,session_id,owner_id,actor_id,target_id,target_version,execution_context,source_snapshot,provider_id,provider,provider_hash,operation_id,request_hash,ownership,organization_connection_id) SELECT $2,org_id,conversation_id,session_id,NULL,actor_id,target_id,target_version,execution_context,source_snapshot,provider_id,provider,provider_hash,'overlap-fixture','0000000000000000000000000000000000000000000000000000000000000000','organization',$3 FROM intelligence_outbound_connections WHERE id=$1")
        .bind(cached_id).bind(overlap_binding).bind(overlap).execute(&mut *tx).await?;
    tx.commit().await?;
    let least = execute(
        &state,
        &private,
        "outbound.prepare",
        json!({"operationId":Uuid::new_v4().to_string(),"providerId":"org-synthetic"}),
    )
    .await?;
    assert_eq!(
        least["organizationConnectionId"],
        json!(connection),
        "overlap chooses the least approved audience deterministically without model credential claims"
    );
    let raw:(String,Option<String>,Option<String>)=sqlx::query_as("SELECT state,response_operation_id,native_event_id FROM intelligence_outbound_connections WHERE id=$1").bind(cached_id).fetch_one(&pool).await?;
    assert_eq!(
        raw,
        ("pending".into(), None, None),
        "cached approval does not fabricate a human/native response"
    );
    execute(
        &state,
        &private,
        "outbound.verified",
        json!({"bindingId":cached_id,"contentDigest":"0".repeat(64)}),
    )
    .await?;
    assert_eq!(
        execute(
            &state,
            &private,
            "outbound.guard",
            json!({"bindingId":cached_id,"phase":"use"})
        )
        .await?["verified"],
        true
    );
    let mut widened = private.clone();
    widened.audience.push(carol);
    assert!(
        execute(
            &state,
            &widened,
            "outbound.guard",
            json!({"bindingId":cached_id,"phase":"use"})
        )
        .await
        .is_err()
    );
    let mut outsider = super::super::browser_context(&state, carol, org, None).await?;
    outsider.conversation_id = Some(unrelated);
    assert!(
        execute(
            &state,
            &outsider,
            "outbound.prepare",
            json!({"operationId":Uuid::new_v4().to_string(),"providerId":"org-synthetic"})
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE agent_conversations SET runtime_url='http://127.0.0.1:2' WHERE id=$1")
        .bind(second)
        .execute(&pool)
        .await?;
    assert!(
        execute(
            &state,
            &private,
            "outbound.guard",
            json!({"bindingId":cached_id,"phase":"use"})
        )
        .await
        .is_err(),
        "other runtime cannot access retained credential"
    );
    sqlx::query("UPDATE agent_conversations SET runtime_url=$2 WHERE id=$1")
        .bind(second)
        .bind(&runtime)
        .execute(&pool)
        .await?;
    let reader = Uuid::new_v4();
    let deny = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Synthetic revoke source read',ARRAY['read'])").bind(reader).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'deny',false,'manual')").bind(deny).bind(org).bind(source).bind(bob).bind(reader).execute(&pool).await?;
    assert!(
        execute(
            &state,
            &private,
            "outbound.guard",
            json!({"bindingId":cached_id,"phase":"use"})
        )
        .await
        .is_err(),
        "cached credential never overrides source permission"
    );
    // Administration can revoke even after the requesting user's source authority is lost.
    assert_eq!(
        post(
            &app,
            id,
            &tokens[0].0,
            &json!({"operationId":Uuid::new_v4().to_string(),"decision":"revoke"})
        )
        .await?
        .0,
        StatusCode::OK
    );
    let status: String = sqlx::query_scalar(
        "SELECT state FROM intelligence_organization_outbound_connections WHERE id=$1",
    )
    .bind(connection)
    .fetch_one(&pool)
    .await?;
    assert_eq!(status, "revoked");
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(deny)
        .execute(&pool)
        .await?;
    assert!(
        execute(
            &state,
            &private,
            "outbound.guard",
            json!({"bindingId":cached_id,"phase":"use"})
        )
        .await
        .is_err(),
        "revocation stops every associated cached binding"
    );
    native_task.abort();
    Ok(())
}

async fn post(
    app: &Router,
    id: Uuid,
    token: &str,
    body: &Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let cookie = format!(
        "foundry-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/outbound-connections/{id}/challenge"))
                .header("Content-Type", "application/json")
                .header("Origin", "http://localhost")
                .header("X-Foundry-CSRF", "synthetic-csrf")
                .header(
                    "Cookie",
                    format!("{}={token}", &cookie[..cookie.len() - 52]),
                )
                .body(Body::from(body.to_string()))?,
        )
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

async fn browser_get(app: &Router, id: Uuid, token: &str) -> anyhow::Result<(StatusCode, String)> {
    let cookie = format!(
        "foundry-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/outbound-connections/{id}/challenge"))
                .header(
                    "Cookie",
                    format!("{}={token}", &cookie[..cookie.len() - 52]),
                )
                .body(Body::empty())?,
        )
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536).await?;
    Ok((status, String::from_utf8(bytes.to_vec())?))
}
async fn native_call(
    state: &AppState,
    ctx: &ExecutionContext,
    capability: &str,
    args: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let conversation = ctx.conversation_id.unwrap();
    let now = Utc::now().timestamp();
    let session: String =
        sqlx::query_scalar("SELECT adam_session_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(&state.pool)
            .await?;
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"adam","aud":"foundry-tools","iat":now,"exp":now+60,"sub":format!("foundry:{}:{}",ctx.organization_id,conversation),"organization_id":ctx.organization_id,"actor_id":ctx.actor_id,"conversation_id":conversation,"session_id":session}),
        &jsonwebtoken::EncodingKey::from_secret(
            std::env::var("FOUNDRY_ADAM_SERVICE_SECRET")?.as_bytes(),
        ),
    )?;
    let response = crate::intelligence::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/internal/agent/conversations/{conversation}/operations"
                ))
                .header("Content-Type", "application/json")
                .header("x-adam-tool-assertion", token)
                .body(Body::from(
                    json!({"capability":capability,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    Ok((
        status,
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 65536).await?)?,
    ))
}
