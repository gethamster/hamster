use super::*;
#[test]
fn dm_proof_rejects_group_stale_or_extra_human() {
    let actor = Uuid::new_v4();
    let route = Route {
        context: ExecutionContext {
            organization_id: Uuid::new_v4(),
            actor_id: actor,
            initiating_actor_id: actor,
            conversation_id: Some(Uuid::new_v4()),
            audience: vec![actor],
            project_id: None,
            resource_id: None,
            policy_revision: 0,
            automation_grant_id: None,
            external_grant_id: None,
            capabilities: vec![],
        },
        request_hash: "proof".into(),
        session_id: "session-original".into(),
        target_id: Uuid::new_v4(),
        target_version: 1,
        respondent_id: actor,
        binding_id: Uuid::new_v4(),
        connection_id: Uuid::new_v4(),
        workspace_id: "T-one".into(),
        external_member_id: "U-bob".into(),
        expires_at: Utc::now() + chrono::Duration::hours(1),
        invocation_id: None,
    };
    let proof = json!({"workspaceId":"T-one","channelId":"D-one","private":true,"isDirectMessage":true,"members":["U-bob"],"observedAt":Utc::now().timestamp()});
    assert_eq!(proof_matches(&route, &proof, None).unwrap(), "D-one");
    for (key, value) in [
        ("members", json!(["U-bob", "U-other"])),
        ("observedAt", json!(Utc::now().timestamp() - 31)),
        ("isDirectMessage", json!(false)),
        ("workspaceId", json!("T-other")),
    ] {
        let mut invalid = proof.clone();
        invalid[key] = value;
        assert!(proof_matches(&route, &invalid, None).is_err());
    }
    assert!(proof_matches(&route, &proof, Some("D-other")).is_err());
}

// Actual owning queries and native HTTP callback; Slack/provider facts are explicit fixtures.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone, no live Slack or model"]
async fn postgres_teammate_question_preserves_author_executor_and_revocation() -> anyhow::Result<()>
{
    use sqlx::{
        PgPool,
        postgres::{PgConnectOptions, PgPoolOptions},
    };
    use std::str::FromStr;
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("outreach_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use anyhow::Context;
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use sha2::{Digest, Sha256};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    sqlx::migrate!().run(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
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
            installation: "outreach-regression".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let charlie = Uuid::new_v4();
    let target = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let source = Uuid::new_v4();
    let connection = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    for actor in [alice, bob, charlie] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outreach synthetic fixture')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    for actor in [bob, charlie] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
    }
    for (id, parent, kind) in [
        (target, org, "thread"),
        (conversation, target, "conversation"),
        (source, target, "document"),
    ] {
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(id)
        .bind(org)
        .bind(parent)
        .bind(kind)
        .bind(alice)
        .execute(&mut *tx)
        .await?;
    }
    for actor in [bob, charlie] {
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, target, actor)
            .await?;
    }
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,creator_id,creation_operation,adam_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,$5,'original-outreach-session','system-agent','synthetic','system','http://127.0.0.1:1','fixture')").bind(conversation).bind(org).bind(target).bind(alice).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut context = super::super::browser_context(&state, alice, org, Some(target)).await?;
    context.conversation_id = Some(conversation);
    assert!(context.audience.contains(&bob) && context.audience.contains(&charlie));
    unsafe {
        std::env::set_var("FOUNDRY_CHANNEL_CONNECTIONS_JSON",json!([{"connectionId":connection,"organizationId":org,"provider":"slack","providerWorkspace":"T-fixture","resourceId":target}]).to_string());
    }
    let administrator = super::super::browser_context(&state, alice, org, None).await?;
    channels::execute(&state,&administrator,"channelbinding.create",json!({"connectionId":connection,"provider":"slack","providerWorkspace":"T-fixture","externalMemberId":"U-bob","actorId":bob,"resourceId":target})).await.context("existing teammate mapping")?;
    // Grant execution belongs to Alice even though the exact human respondent is Bob.
    let grant=c::execute(&state,&context,"automation.grant.create",json!({"operationId":Uuid::new_v4().to_string(),"targetId":target,"action":"agent.invoke","expiresAt":Utc::now()+chrono::Duration::hours(1),"maxInvocations":1,"tokenBudget":1000,"maxAttempts":1})).await.context("grant create")?;
    let grant = c::id(&grant, "id")?;
    context.automation_grant_id = Some(grant);
    let invocation=c::execute(&state,&context,"invocation.create",json!({"operationId":Uuid::new_v4().to_string(),"grantId":grant,"targetId":target,"targetVersion":1,"action":"agent.invoke","arguments":{},"workRef":{"conversationId":conversation,"sessionId":"original-outreach-session"},"maxTokens":100,"maxAttempts":1,"deadline":Utc::now()+chrono::Duration::minutes(30)})).await.context("invocation create")?;
    let invocation = c::id(&invocation, "id")?;
    sqlx::query("UPDATE intelligence_invocations SET state='running',work_ref=jsonb_build_object('conversationId',$2::text,'sessionId','original-outreach-session') WHERE id=$1").bind(invocation).bind(conversation.to_string()).execute(&pool).await?;
    sqlx::query("UPDATE agent_conversations SET automation_grant_id=$2 WHERE id=$1")
        .bind(conversation)
        .bind(grant)
        .execute(&pool)
        .await?;
    context.automation_grant_id = Some(grant);
    sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,1,$4,$5)").bind(org).bind(conversation).bind(source).bind(alice).bind(context.policy_revision).execute(&pool).await?;
    let secret = Uuid::new_v4().to_string().repeat(2);
    unsafe {
        std::env::set_var("FOUNDRY_ADAM_SERVICE_SECRET", &secret);
    }
    let args = json!({"operationId":Uuid::new_v4().to_string(),"respondentId":bob,"connectionId":connection});
    let prepared = native_operation(&state, &context, "outreach.prepare", args.clone())
        .await
        .context("prepare route")?;
    assert!(prepared.get("text").is_none());
    assert_eq!(
        native_operation(&state, &context, "outreach.prepare", args).await?,
        prepared,
        "route replay never regenerates expiry"
    );
    let route = c::id(&prepared, "routeId")?;
    let proof = json!({"workspaceId":"T-fixture","channelId":"D-bob","private":true,"isDirectMessage":true,"members":["U-bob"],"observedAt":Utc::now().timestamp()});
    let scope = json!({"organizationId":org,"actorId":alice,"conversationId":conversation,"sessionId":"original-outreach-session"});
    let mut bind = json!({"routeId":route,"scope":scope,"audienceProof":proof});
    bind["audienceProof"]["members"] = json!(["U-bob", "U-other"]);
    assert!(broker(&state, "notification.bind", bind).await.is_err());
    broker(
        &state,
        "notification.bind",
        json!({"routeId":route,"scope":scope,"audienceProof":proof}),
    )
    .await?;
    let question = json!({"requestId":"q-outreach","kind":"question","prompt":"Which dependency should we prioritize?","allowFreeform":true,"action":{"kind":"tool-call","callId":"q-outreach","toolName":"ask_question","input":{"teammateRouteId":route}}});
    let history=Arc::new(Mutex::new(json!({"type":"input.requested","meta":{"id":"committed-question","deliveryIds":["real-delivery-fixture"]},"data":{"requests":[question]}}).to_string()+"\n"));
    let counts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let read = history.clone();
    let writes = counts.clone();
    let identities = seen.clone();
    let verification_secret = secret.clone();
    let app = Router::new()
        .route(
            "/eve/v1/session/original-outreach-session/stream",
            get(move || {
                let history = read.clone();
                async move { history.lock().unwrap().clone() }
            }),
        )
        .route(
            "/eve/v1/session/original-outreach-session",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let calls = writes.clone();
                let seen = identities.clone();
                let secret = verification_secret.clone();
                async move {
                    let mut validation =
                        jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
                    validation.set_audience(&["adam-foundry"]);
                    validation.set_issuer(&["foundry"]);
                    let claims = jsonwebtoken::decode::<Value>(
                        headers["x-foundry-assertion"].to_str().unwrap(),
                        &jsonwebtoken::DecodingKey::from_secret(secret.as_bytes()),
                        &validation,
                    )
                    .unwrap()
                    .claims;
                    seen.lock()
                        .unwrap()
                        .push(json!({"claims":claims,"body":body}));
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            StatusCode::BAD_GATEWAY,
                            Json(json!({"error":"fixture-lost-receipt"})),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"sessionId":"original-outreach-session"})),
                        )
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    unsafe {
        std::env::set_var("FOUNDRY_ADAM_URL", format!("http://{address}"));
    }
    sqlx::query("UPDATE agent_conversations SET runtime_url=$2 WHERE id=$1")
        .bind(conversation)
        .bind(format!("http://{address}"))
        .execute(&pool)
        .await?;
    // Trusted committed runtime observation binds this exact authored question to the origin session.
    let mut tx = pool.begin().await?;
    let observed = events::enqueue_in_tx(
        &mut tx,
        org,
        &events::Envelope {
            resource_id: conversation,
            producer: "system-agent:committed-runtime".into(),
            operation_id: "committed-question".into(),
            direction: "observe".into(),
            kind: "input.requested".into(),
            payload: json!({"eventId":"committed-question"}),
            connection_id: None,
            provider_message_id: None,
            thread_key: None,
            body_digest: None,
        },
    )
    .await?;
    sqlx::query("UPDATE intelligence_events SET context=$2 WHERE id=$1").bind(c::id(&observed,"id")?).bind(json!({"authority":"emitting-step","scope":scope,"eventId":"committed-question","inputRequestIds":["q-outreach"]})).execute(&mut *tx).await?;
    tx.commit().await?;
    presentation::capture_native_inputs(&state, &context)
        .await
        .context("capture exact native request")?;
    let input: Uuid =
        sqlx::query_scalar("SELECT id FROM intelligence_native_inputs WHERE conversation_id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    let mut tx = pool.begin().await?;
    let identity = resume_identity_in_tx(&state, &mut tx, input, bob)
        .await?
        .unwrap();
    assert_eq!(identity.actor_id, alice);
    assert_eq!(identity.invocation_id, Some(invocation));
    tx.commit().await?;
    let claimed = broker(
        &state,
        "notification.claim",
        json!({"connectionId":connection}),
    )
    .await?;
    let claim = &claimed["notifications"][0];
    assert!(claim.is_object());
    assert!(claim.get("text").is_none() && claim.get("payload").is_none());
    let event = c::id(claim, "eventId")?;
    let lease = c::id(claim, "leaseId")?;
    let authorize = json!({"routeId":route,"eventId":event,"leaseId":lease,"audienceProof":proof});
    let outgoing = broker(&state, "notification.authorize", authorize.clone()).await?;
    assert!(
        outgoing["payload"]["text"]
            .as_str()
            .unwrap()
            .contains("Which dependency")
    );
    // A remote root can precede its local receipt: never fall through to a replacement chat.
    assert!(broker(&state,"notification.reply",json!({"connectionId":connection,"workspaceId":"T-fixture","channelId":"D-bob","threadTs":"123.456","verifiedSlackSignature":true})).await.is_err());
    assert!(broker(&state,"notification.lookup",json!({"connectionId":connection,"workspaceId":"T-fixture","channelId":"D-bob","threadTs":"123.456"})).await.is_err());
    assert_eq!(broker(&state,"notification.lookup",json!({"connectionId":connection,"workspaceId":"T-fixture","channelId":"D-unrelated","threadTs":"123.456"})).await?["matched"],false);
    assert!(broker(&state,"notification.complete",json!({"routeId":route,"eventId":event,"leaseId":lease,"state":"suppressed","receipt":{"reason":"uncertain"}})).await.is_err());
    // Generic actor operations cannot forge owning envelopes, leases or accepted provider receipts.
    let before: Value =
        sqlx::query_scalar("SELECT to_jsonb(e) FROM intelligence_events e WHERE id=$1")
            .bind(event)
            .fetch_one(&pool)
            .await?;
    for (op, arg) in [
        (
            "event.enqueue",
            json!({"resourceId":target,"producer":PRODUCER,"operationId":"forged","direction":"outbox","kind":"teammate.question","payload":{"text":"forged"}}),
        ),
        ("event.lease", json!({"id":event})),
        (
            "event.complete",
            json!({"id":event,"leaseId":lease,"state":"complete","receipt":{"providerMessageId":"forged"}}),
        ),
    ] {
        assert!(events::execute(&state, &context, op, arg).await.is_err());
    }
    let after: Value =
        sqlx::query_scalar("SELECT to_jsonb(e) FROM intelligence_events e WHERE id=$1")
            .bind(event)
            .fetch_one(&pool)
            .await?;
    assert_eq!(before, after);
    // Lost outcome after body authorization only reconciles; no second first-post authorization.
    sqlx::query("UPDATE intelligence_events SET lease_until=now()-interval '1 second' WHERE id=$1")
        .bind(event)
        .execute(&pool)
        .await?;
    let redrive = broker(
        &state,
        "notification.claim",
        json!({"connectionId":connection}),
    )
    .await?;
    let redrive = &redrive["notifications"][0];
    assert_eq!(redrive["reconcileOnly"], true);
    let lease = c::id(redrive, "leaseId")?;
    broker(
        &state,
        "notification.authorize",
        json!({"routeId":route,"eventId":event,"leaseId":lease,"audienceProof":proof}),
    )
    .await?;
    let receipt =
        json!({"providerMessageId":"123.456","channelId":"D-bob","clientMessageId":event});
    broker(&state,"notification.complete",json!({"routeId":route,"eventId":event,"leaseId":lease,"state":"complete","receipt":receipt})).await?;
    let lookup = json!({"connectionId":connection,"workspaceId":"T-fixture","channelId":"D-bob","threadTs":"123.456"});
    assert_eq!(
        broker(&state, "notification.lookup", lookup.clone()).await?["matched"],
        true
    );
    let text = "answer q-outreach: Permission changes";
    let answer = json!({"connectionId":connection,"workspaceId":"T-fixture","channelId":"D-bob","threadTs":"123.456","externalMemberId":"U-bob","providerMessageId":"reply-exact","inputRequestId":"q-outreach","answer":"Permission changes","text":text,"textDigest":hex::encode(Sha256::digest(text.as_bytes())),"verifiedSlackSignature":true,"audienceProof":proof});
    let mut protected = answer.clone();
    protected["inputRequestId"] = json!("approve-a-release");
    assert!(
        broker(&state, "notification.reply", protected)
            .await
            .is_err()
    );
    assert!(
        broker(&state, "notification.reply", answer.clone())
            .await
            .is_err()
    );
    let replied = broker(&state, "notification.reply", answer.clone())
        .await
        .context("retry original native callback")?;
    assert_eq!(replied["receipt"]["sessionId"], "original-outreach-session");
    assert_eq!(
        broker(&state, "notification.reply", answer.clone()).await?,
        replied
    );
    assert_eq!(counts.load(Ordering::SeqCst), 2);
    let calls = seen.lock().unwrap();
    assert_eq!(
        calls[0]["body"]["deliveryId"],
        calls[1]["body"]["deliveryId"]
    );
    assert_eq!(calls[1]["claims"]["actor_id"], alice.to_string());
    assert_eq!(calls[1]["claims"]["automation_grant_id"], grant.to_string());
    assert_eq!(calls[1]["claims"]["invocation_id"], invocation.to_string());
    drop(calls);
    let (author, session): (Uuid, String) =
        sqlx::query_as("SELECT replied_by,session_id FROM intelligence_native_inputs WHERE id=$1")
            .bind(input)
            .fetch_one(&pool)
            .await?;
    assert_eq!(author, bob);
    assert_eq!(session, "original-outreach-session");
    // Cancellation is an immutable owning observation and cannot be bypassed by prepare replay.
    let cancelled_args = json!({"operationId":Uuid::new_v4().to_string(),"respondentId":bob,"connectionId":connection});
    let cancelled =
        native_operation(&state, &context, "outreach.prepare", cancelled_args.clone()).await?;
    native_operation(
        &state,
        &context,
        "outreach.cancel",
        json!({"operationId":Uuid::new_v4().to_string(),"routeId":cancelled["routeId"]}),
    )
    .await?;
    assert!(
        execute(&state, &context, "outreach.prepare", cancelled_args)
            .await
            .is_err()
    );
    assert!(
        broker(
            &state,
            "notification.bind",
            json!({"routeId":cancelled["routeId"],"scope":scope,"audienceProof":proof})
        )
        .await
        .is_err()
    );
    // Revocation through the owning grant API blocks the original execution before source changes.
    c::execute(
        &state,
        &context,
        "automation.grant.revoke",
        json!({"id":grant}),
    )
    .await?;
    let mut tx = pool.begin().await?;
    assert!(
        resume_identity_in_tx(&state, &mut tx, input, bob)
            .await
            .is_err()
    );
    drop(tx);
    // A source-specific ACL revoke leaves work read intact; generic events must never reveal body/receipt.
    let denied_role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Source read denial',ARRAY['read'])").bind(denied_role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'deny',false,'manual')").bind(Uuid::new_v4()).bind(org).bind(source).bind(bob).bind(denied_role).execute(&pool).await?;
    state.authz.check(bob, org, target, "read").await?;
    assert!(state.authz.check(bob, org, source, "read").await.is_err());
    let mut tx = pool.begin().await?;
    let stored_route = load(&mut tx, route).await?;
    let bound = verified(&mut tx, route, &stored_route).await?;
    assert!(
        source_valid(&state, &mut tx, &stored_route, &bound)
            .await
            .is_err()
    );
    drop(tx);
    // Deleting a formerly shared source leaves target read but denies private owning text/receipt.
    sqlx::query("DELETE FROM resources WHERE id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    state.authz.check(bob, org, target, "read").await?;
    let mut bob_context = super::super::browser_context(&state, bob, org, Some(target)).await?;
    bob_context.conversation_id = Some(conversation);
    let listed = events::execute(
        &state,
        &bob_context,
        "event.list",
        json!({"resourceId":target}),
    )
    .await?;
    for row in listed["events"].as_array().unwrap() {
        if row["producer"]
            .as_str()
            .is_some_and(|p| p.starts_with("foundry:") || p.starts_with("system-agent:"))
        {
            assert!(row.get("payload").is_none() && row.get("receipt").is_none());
        }
    }
    assert!(broker(&state, "notification.reply", answer).await.is_err());
    assert!(broker(&state, "notification.lookup", lookup).await.is_err());
    server.abort();
    Ok(())
}

async fn native_operation(
    state: &AppState,
    context: &ExecutionContext,
    capability: &str,
    args: Value,
) -> anyhow::Result<Value> {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let conversation = context.conversation_id.unwrap();
    let now = Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"adam","aud":"foundry-tools","iat":now,"exp":now+60,"sub":format!("foundry:{}:{conversation}",context.organization_id),"organization_id":context.organization_id,"actor_id":context.actor_id,"conversation_id":conversation,"session_id":"original-outreach-session"}),
        &jsonwebtoken::EncodingKey::from_secret(
            std::env::var("FOUNDRY_ADAM_SERVICE_SECRET")?.as_bytes(),
        ),
    )?;
    let response = super::super::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/internal/agent/conversations/{conversation}/operations"
                ))
                .header("content-type", "application/json")
                .header("x-adam-tool-assertion", token)
                .body(Body::from(
                    json!({"capability":capability,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "actual native automation capability admission"
    );
    Ok(serde_json::from_slice(
        &to_bytes(response.into_body(), 1024 * 1024).await?,
    )?)
}
