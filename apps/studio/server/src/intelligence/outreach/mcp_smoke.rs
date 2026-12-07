use super::*;
use anyhow::Context;
use std::sync::{Arc, Mutex};

// A private Chief ask (Alice's) routes one question to Charlie's agent connection. Charlie reads
// and answers only that question; Bob, with no route, sees nothing; the answer resumes Alice's
// session as Alice; and no organization-wide authorization revision changes.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone, no live model"]
async fn postgres_private_chief_asks_a_teammate_over_mcp() -> anyhow::Result<()> {
    run(Hears::StudioWebhook, true).await
}

// The same flow when Charlie's bot is OpenAI's Dots (or ChatGPT): it subscribes itself with
// `events/subscribe` instead of a webhook set in Studio, with that call's default 24-hour TTL.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone, no live model"]
async fn postgres_private_chief_asks_a_self_subscribing_teammate() -> anyhow::Result<()> {
    run(Hears::ClientSubscription, true).await
}

// The same flow when the Chief workspace cannot deliver its committed-runtime proof,
// as in a live stack, where Studio's own read of the session stream stands in for it.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone, no live model"]
async fn postgres_private_chief_asks_a_teammate_without_the_agent_proof() -> anyhow::Result<()> {
    run(Hears::StudioWebhook, false).await
}

/// How Charlie's bot hears about System events.
#[derive(Clone, Copy)]
enum Hears {
    /// A webhook set in Studio settings (a Grok routine, a Cursor automation).
    StudioWebhook,
    /// The client's own `events/subscribe` (Dots, ChatGPT).
    ClientSubscription,
}

async fn run(hears: Hears, agent_proof: bool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("outreach_mcp", 8).await?;
    let result = exercise(scratch.pool().clone(), hears, agent_proof).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool, hears: Hears, agent_proof: bool) -> anyhow::Result<()> {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    studio_db::migrate(&pool).await?;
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
            installation: "outreach-mcp-regression".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let (alice, bob, charlie, dana) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let (project, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    let session = "private-chief-session";
    let mut tx = pool.begin().await?;
    for actor in [alice, bob, charlie, dana] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outreach MCP synthetic fixture')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    for actor in [bob, charlie, dana] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Fixture','fixture')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(alice).execute(&mut *tx).await?;
    // A Chief conversation: private, parented to the organization, so project access never reaches it.
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
        .bind(conversation).bind(org).bind(project).bind(alice).execute(&mut *tx).await?;
    // As conversations::ensure does: the creator owns their private conversation.
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, conversation, alice)
        .await?;
    for actor in [bob, charlie, dana] {
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, project, actor)
            .await?;
    }
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,'mcp-invocation-fixture',$5,'system-agent','synthetic','system','http://127.0.0.1:1','fixture')")
        .bind(conversation).bind(org).bind(project).bind(alice).bind(session).execute(&mut *tx).await?;
    // Only Charlie has an agent connection in the project to receive a question.
    let charlie_connection = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'fixture','Grok','fixture-hash',now()+interval '1 hour')")
        .bind(charlie_connection).bind(charlie).bind(org).bind(project).execute(&mut *tx).await?;
    tx.commit().await?;

    // Exercise the actual native context: project readers are not readers of
    // Alice's private conversation, even when they may receive a routed question.
    let context = super::super::native_context(
        &state,
        &super::super::Claims {
            organization_id: org,
            conversation_id: conversation,
            actor_id: alice,
            turn_id: None,
            session_id: session.into(),
            external_grant_id: None,
            root_session_id: None,
            parent_session_id: None,
            parent_call_id: None,
            specialist: None,
        },
        false,
        None,
    )
    .await?;
    assert_eq!(context.audience, vec![alice]);
    assert_eq!(context.resource_id, Some(project));
    assert_eq!(context.project_id, Some(project));
    let revision = |pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_one(&pool)
            .await
    };
    let before = revision(pool.clone()).await?;

    let prepare = |respondent: Uuid| json!({"operationId":Uuid::new_v4().to_string(),"respondentId":respondent});
    // The incident hand-off's connection Studio holds for Bob is not his bot.
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,'Incident hand-off','fixture-hash-handoff',now()+interval '30 days')")
        .bind(Uuid::new_v4()).bind(bob).bind(org).bind(project).bind(crate::signal_discovery::HANDOFF_CLIENT).execute(&pool).await?;
    let unconnected = execute(&state, &context, "outreach.prepare", prepare(bob)).await;
    let refusal = unconnected.as_ref().map_err(|e| e.to_string()).err();
    assert!(
        matches!(unconnected, Err(AppError::Unavailable(_))),
        "a teammate without an agent connection cannot receive the question: {refusal:?}"
    );
    assert!(
        refusal.unwrap().contains("no bot connected"),
        "the refusal is something Chief can tell the person"
    );
    assert!(
        execute(&state, &context, "outreach.prepare", prepare(alice))
            .await
            .is_err()
    );
    // Bob connects Grok to the project; now Chief can ask him too.
    let bob_connection = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'fixture','Grok','fixture-hash-bob',now()+interval '1 hour')")
        .bind(bob_connection).bind(bob).bind(org).bind(project).execute(&pool).await?;
    // Charlie's bot gets Studio updates for every ask, by Studio webhook or by its own
    // subscription (as events/subscribe stores it). Bob's own subscription covers only one of
    // his own asks, which alerts nobody about Alice's.
    let (origin, expiry) = match hears {
        Hears::StudioWebhook => ("studio", None),
        Hears::ClientSubscription => ("client", Some(Utc::now() + chrono::Duration::hours(24))),
    };
    sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at) VALUES($1,$2,'discovery.updated','{}','https://example.com/hook','whsec_fixture',$3,$4)")
        .bind(format!("sub_{}", Uuid::new_v4().simple())).bind(charlie_connection).bind(origin).bind(expiry).execute(&pool).await?;
    sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at) VALUES($1,$2,'discovery.updated',$3,'https://example.com/bob','whsec_fixture','client',now()+interval '24 hours')")
        .bind(format!("sub_{}", Uuid::new_v4().simple())).bind(bob_connection).bind(json!({"invocationId":Uuid::new_v4()})).execute(&pool).await?;
    let args = prepare(charlie);
    let prepared = execute(&state, &context, "outreach.prepare", args.clone())
        .await
        .context("prepare private route")?;
    assert_eq!(prepared["destination"], "agent-connection");
    assert_eq!(prepared["verified"], true);
    assert_eq!(prepared["notified"], true);
    assert!(prepared.get("tellPerson").is_none());
    assert_eq!(
        execute(&state, &context, "outreach.prepare", args).await?["routeId"],
        prepared["routeId"],
        "a replayed prepare returns the same route"
    );
    let route = c::id(&prepared, "routeId")?;
    let bob_prepared = execute(&state, &context, "outreach.prepare", prepare(bob)).await?;
    assert_eq!(bob_prepared["notified"], false, "nothing alerts Bob's bot");
    assert!(
        bob_prepared["tellPerson"]
            .as_str()
            .is_some_and(|t| t.contains("will not alert")),
        "{bob_prepared}"
    );
    let bob_route = c::id(&bob_prepared, "routeId")?;

    // The harness: Alice's session asks Charlie about architecture and Bob about his related
    // work, one routed question each, and accepts the answers.
    let question = json!({"requestId":"q-mcp","kind":"question","prompt":"Which messaging layer should this feature use?","allowFreeform":true,"action":{"kind":"tool-call","callId":"q-mcp","toolName":"ask_question","input":{"teammateRouteId":route,"privateNote":"never shown"}}});
    let bob_question = json!({"requestId":"q-bob","kind":"question","prompt":"Can this reuse the sync you are building?","allowFreeform":true,"action":{"kind":"tool-call","callId":"q-bob","toolName":"ask_question","input":{"teammateRouteId":bob_route}}});
    // With the agent's proof, Alice's own question shares the batch: the batch then waits for
    // her answer too, so the runtime never ignores it.
    let asker_question = agent_proof;
    let alice_question = json!({"requestId":"q-alice","kind":"question","prompt":"When should saved carts launch?","allowFreeform":true,"action":{"kind":"tool-call","callId":"q-alice","toolName":"ask_question","input":{}}});
    let mut batch = vec![question.clone(), bob_question];
    if asker_question {
        batch.push(alice_question);
    }
    let history = json!({"type":"input.requested","meta":{"id":"committed-mcp-question","deliveryIds":["fixture-delivery"]},"data":{"requests":batch}}).to_string() + "\n";
    let history = Arc::new(Mutex::new(history));
    let stream_history = history.clone();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let posts = seen.clone();
    let secret = Uuid::new_v4().to_string().repeat(2);
    let verification = secret.clone();
    let app = Router::new()
        .route(
            &format!("/eve/v1/session/{session}/stream"),
            get(move || {
                let history = stream_history.lock().unwrap().clone();
                async move { history }
            }),
        )
        .route(
            &format!("/eve/v1/session/{session}"),
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let posts = posts.clone();
                let secret = verification.clone();
                async move {
                    let claims = crate::identity_fixture::session_context(
                        headers["x-studio-assertion"].to_str().unwrap(),
                        &secret,
                    );
                    posts
                        .lock()
                        .unwrap()
                        .push(json!({"claims":claims,"body":body}));
                    (StatusCode::OK, Json(json!({"sessionId":session})))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", &secret);
        std::env::set_var("STUDIO_HARNESS_URL", format!("http://{address}"));
    }
    sqlx::query("UPDATE agent_conversations SET runtime_url=$2 WHERE id=$1")
        .bind(conversation)
        .bind(format!("http://{address}"))
        .execute(&pool)
        .await?;
    let scope = json!({"organizationId":org,"actorId":alice,"conversationId":conversation,"sessionId":session});
    // The committed-runtime proof the Chief agent sends, when it can.
    if agent_proof {
        let mut tx = pool.begin().await?;
        let observed = events::enqueue_in_tx(
            &mut tx,
            org,
            &events::Envelope {
                resource_id: conversation,
                producer: "system-agent:committed-runtime".into(),
                operation_id: "committed-mcp-question".into(),
                direction: "observe".into(),
                kind: "input.requested".into(),
                payload: json!({"eventId":"committed-mcp-question"}),
                connection_id: None,
                provider_message_id: None,
                thread_key: None,
                body_digest: None,
            },
        )
        .await?;
        sqlx::query("UPDATE intelligence_events SET context=$2 WHERE id=$1").bind(c::id(&observed,"id")?).bind(json!({"authority":"emitting-step","scope":scope,"eventId":"committed-mcp-question","inputRequestIds":["q-mcp","q-bob","q-alice"],"respondentId":alice,"targetId":conversation.to_string(),"targetVersion":1,"audience":super::super::browser_context(&state, alice, org, Some(conversation)).await?.audience,"policyRevision":context.policy_revision})).execute(&mut *tx).await?;
        tx.commit().await?;
    }

    // An unrelated conversation/access update must not invalidate a routed
    // question: its live route still rechecks the actual permissions and sources.
    let unrelated_changes = if !agent_proof {
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(org)
            .execute(&pool)
            .await?;
        1
    } else {
        0
    };
    // Charlie never reads the conversation, only the routed question.
    assert!(
        crate::integrations::conversations::load(&state, charlie, conversation, "read")
            .await
            .is_err()
    );
    let requests = presentation::routed_requests(&state, charlie, project, conversation)
        .await
        .context("teammate reads the routed question")?;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0]["prompt"], question["prompt"]);
    assert!(requests[0].get("action").is_none(), "no tool-call input");
    assert!(!json!(requests).to_string().contains("never shown"));
    // Each teammate sees only their own question and cannot answer the other's.
    let bobs = presentation::routed_requests(&state, bob, project, conversation).await?;
    assert_eq!(bobs.len(), 1, "{bobs:?}");
    assert_eq!(bobs[0]["requestId"], "q-bob");
    let mut owner_questions = presentation::channel_requests(&state, alice, conversation).await?;
    question_delivery(&state, alice, conversation, &mut owner_questions).await?;
    let bob_status = owner_questions
        .iter()
        .find(|q| q["requestId"] == "q-bob")
        .unwrap();
    assert_eq!(bob_status["outreach"]["routeAvailable"], true);
    assert_eq!(bob_status["outreach"]["notificationConfigured"], false);
    assert!(
        bob_status["outreach"]["guidance"]
            .as_str()
            .unwrap()
            .contains("check their questions")
    );
    let charlie_status = owner_questions
        .iter()
        .find(|q| q["requestId"] == "q-mcp")
        .unwrap();
    assert_eq!(charlie_status["outreach"]["notificationConfigured"], true);
    assert!(
        question_delivery(&state, dana, conversation, &mut owner_questions.clone())
            .await
            .is_err()
    );
    sqlx::query("UPDATE mcp_event_subscriptions SET arguments=$2 WHERE grant_id=$1")
        .bind(bob_connection)
        .bind(json!({"invocationId":conversation}))
        .execute(&pool)
        .await?;
    question_delivery(&state, alice, conversation, &mut owner_questions).await?;
    assert_eq!(
        owner_questions
            .iter()
            .find(|q| q["requestId"] == "q-bob")
            .unwrap()["outreach"]["notificationConfigured"],
        true
    );
    sqlx::query("UPDATE agent_connections SET expires_at=now()-interval '1 second' WHERE id=$1")
        .bind(bob_connection)
        .execute(&pool)
        .await?;
    question_delivery(&state, alice, conversation, &mut owner_questions).await?;
    assert_eq!(
        owner_questions
            .iter()
            .find(|q| q["requestId"] == "q-bob")
            .unwrap()["outreach"]["routeAvailable"],
        false
    );
    sqlx::query("UPDATE agent_connections SET expires_at=now()+interval '1 hour' WHERE id=$1")
        .bind(bob_connection)
        .execute(&pool)
        .await?;

    assert!(
        presentation::routed_replies(
            &state,
            bob,
            project,
            conversation,
            &[presentation::RoutedAnswer {
                request_id: "q-mcp",
                operation: "op-bob-1",
                answer: "No"
            }]
        )
        .await
        .is_err()
    );
    assert!(
        matches!(
            presentation::routed_requests(&state, dana, project, conversation).await,
            Err(AppError::NotFound)
        ),
        "a member Chief did not ask sees nothing"
    );
    let held = presentation::routed_replies(
        &state,
        bob,
        project,
        conversation,
        &[presentation::RoutedAnswer {
            request_id: "q-bob",
            operation: "op-bob-2",
            answer: "Yes: reuse wishlist-sync.",
        }],
    )
    .await
    .context("Bob answers his own question")?
    .remove(0);
    // The runtime ignores the rest of a batch after its first response, so Bob's answer waits
    // for Charlie's instead of being sent alone.
    assert_eq!(held["state"], "held", "{held}");
    assert!(seen.lock().unwrap().is_empty(), "nothing sent yet");
    assert!(
        presentation::routed_requests(&state, bob, project, conversation)
            .await?
            .is_empty(),
        "an answered question is not offered again"
    );

    // Over the System MCP, through Charlie's own connection: the event sweep finds the ask,
    // `read discovery/<ask>` shows only the question, and `update` answers it.
    let grant = crate::agent_access::home_grant(&state, charlie_connection).await?;
    let changed = crate::system_mcp::events::store::changed_invocations(
        &pool,
        &grant,
        &[grant.project_id],
        None,
        Utc::now() - chrono::Duration::hours(1),
        false,
    )
    .await?;
    assert!(
        changed.iter().any(|(_, id, _)| *id == conversation),
        "{changed:?}"
    );
    let mcp = |operation: &'static str, args: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            crate::integrations::external_agents::execute(&state, &grant, operation, &args).await
        }
    };
    let read = mcp("chief.get", json!({"invocationId":conversation}))
        .await
        .context("teammate reads the ask over MCP")?;
    assert_eq!(read["status"], "input_required", "{read}");
    assert_eq!(read["teammateAsk"], true);
    assert_eq!(read["inputRequests"]["q-mcp"]["prompt"], question["prompt"]);
    assert!(read.get("result").is_none() && read.get("progress").is_none());
    // `read discovery/requests` finds the same ask without its ID.
    let waiting = mcp("chief.waiting", json!({})).await?;
    assert_eq!(waiting["asks"], json!([read]), "{waiting}");
    let answered = mcp(
        "chief.update",
        json!({"invocationId":conversation,"responses":[{"requestId":"q-mcp","text":"Use the event bus."}]}),
    )
    .await
    .context("teammate answers over MCP")?;
    assert_eq!(answered["answered"], json!(["q-mcp"]));
    if asker_question {
        // Alice's own question is still open, so Charlie's answer waits too; hers sends all.
        assert_eq!(answered["held"], true, "{answered}");
        assert!(
            seen.lock().unwrap().is_empty(),
            "nothing sent before Alice answers"
        );
        presentation::channel_reply(
            &state,
            alice,
            conversation,
            "q-alice",
            "op-alice-1",
            "Launch in May.",
        )
        .await
        .context("Alice answers her own question")?;
    } else {
        assert_eq!(answered["held"], false, "the last answer sends the batch");
    }
    // Charlie's answer completes the batch: both answers reach Alice's session in one call,
    // resumed as Alice, never as a teammate.
    let posted = seen.lock().unwrap().clone();
    assert_eq!(posted.len(), 1, "{posted:?}");
    let mut sent: Vec<String> = posted[0]["body"]["inputResponses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r.to_string())
        .collect();
    sent.sort();
    let mut expected = vec![
        json!({"requestId":"q-mcp","text":"Use the event bus."}).to_string(),
        json!({"requestId":"q-bob","text":"Yes: reuse wishlist-sync."}).to_string(),
    ];
    if asker_question {
        expected.push(json!({"requestId":"q-alice","text":"Launch in May."}).to_string());
    }
    expected.sort();
    assert_eq!(sent, expected, "the whole batch in one send");
    let unsent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_native_inputs WHERE conversation_id=$1 AND state='pending'",
    )
    .bind(conversation)
    .fetch_one(&pool)
    .await?;
    assert_eq!(unsent, 0, "both answers are marked sent");
    for post in &posted {
        let claims = post["claims"].to_string();
        assert!(
            claims.contains(&alice.to_string())
                && !claims.contains(&charlie.to_string())
                && !claims.contains(&bob.to_string()),
            "the asker's session resumes as the asker: {claims}"
        );
    }
    assert!(
        presentation::routed_requests(&state, charlie, project, conversation)
            .await?
            .is_empty(),
        "an answered question is no longer pending"
    );
    assert_eq!(
        revision(pool.clone()).await?,
        before + unrelated_changes,
        "routing and answering do not change the organization-wide revision"
    );

    let outcome = mcp(
        "chief.get",
        json!({"invocationId":conversation,"requestId":"q-mcp"}),
    )
    .await?;
    assert_eq!(
        outcome["question"]["answer"],
        json!({"text":"Use the event bus."})
    );
    assert_eq!(outcome["question"]["repliedBy"], json!(charlie));
    assert!(outcome.get("result").is_none() && outcome.get("progress").is_none());
    assert!(
        mcp(
            "chief.get",
            json!({"invocationId":conversation,"requestId":"q-bob"})
        )
        .await
        .is_err()
    );
    let later = mcp("chief.update", json!({"invocationId":conversation,"responses":[{"requestId":"q-mcp","text":"Use a different service."}]})).await?;
    assert_eq!(later["alreadyAnswered"], true);
    assert_eq!(
        later["answeredRequests"][0]["answer"],
        json!({"text":"Use the event bus."})
    );
    let replay = mcp("chief.update", json!({"invocationId":conversation,"responses":[{"requestId":"q-mcp","text":"Use the event bus."}]})).await?;
    assert_eq!(replay["alreadyAnswered"], false);
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "competing answers and exact retries never resume twice"
    );
    let event_view = mcp(
        "chief.get",
        json!({"invocationId":conversation,"questionOutcomes":true}),
    )
    .await?;
    assert_eq!(event_view["status"], "answered");
    assert_eq!(event_view["answeredRequests"].as_array().unwrap().len(), 1);

    // Only the asker cancels; afterwards the teammate sees nothing of the ask.
    let mut charlie_context = super::super::browser_context(&state, charlie, org, None).await?;
    charlie_context.conversation_id = Some(conversation);
    let cancel = json!({"operationId":Uuid::new_v4().to_string(),"routeId":route});
    assert!(
        execute(&state, &charlie_context, "outreach.cancel", cancel.clone())
            .await
            .is_err()
    );
    execute(&state, &context, "outreach.cancel", cancel).await?;
    // A subsequent owner question still binds to Alice's execution identity even after
    // Charlie's route is cancelled; the answer's human authorship remains Charlie's.
    let answered_input = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='q-mcp'")
        .bind(conversation).fetch_one(&pool).await?;
    assert_eq!(answered_input.get::<Uuid, _>("replied_by"), charlie);
    assert_eq!(
        recorded_reply_actor(&mut *pool.acquire().await?, &answered_input).await?,
        alice
    );
    assert!(matches!(
        presentation::routed_requests(&state, charlie, project, conversation).await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        mcp("chief.get", json!({"invocationId":conversation})).await,
        Err(AppError::NotFound)
    ));
    assert_eq!(mcp("chief.waiting", json!({})).await?["asks"], json!([]));
    // A cancelled route stops the event sweep from revisiting the ask for Charlie.
    let changed = crate::system_mcp::events::store::changed_invocations(
        &pool,
        &grant,
        &[grant.project_id],
        None,
        Utc::now() - chrono::Duration::hours(1),
        false,
    )
    .await?;
    assert!(
        !changed.iter().any(|(_, id, _)| *id == conversation),
        "{changed:?}"
    );
    let principal = crate::agent_access::local_principal()?;
    let delivery = presentation::eve_delivery(
        &principal,
        org,
        conversation,
        alice,
        posted[0]["body"]["deliveryId"].as_str().unwrap(),
    );
    let followup = json!({"requestId":"q-referral","kind":"question","prompt":"May I ask Dana about sign-in?","allowFreeform":true,"action":{"kind":"tool-call","callId":"q-referral","toolName":"ask_question","input":{}}});
    history.lock().unwrap().push_str(&(json!({"type":"input.requested","meta":{"id":"owner-referral-question","deliveryIds":[delivery]},"data":{"requests":[followup]}}).to_string() + "\n"));
    let questions = presentation::channel_requests(&state, alice, conversation).await?;
    assert!(questions.iter().any(|q| q["requestId"] == "q-referral"));
    let respondent: Uuid = sqlx::query_scalar("SELECT respondent_id FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='q-referral'")
        .bind(conversation).fetch_one(&pool).await?;
    assert_eq!(
        respondent, alice,
        "the referral approval belongs to the asker"
    );
    server.abort();
    Ok(())
}
