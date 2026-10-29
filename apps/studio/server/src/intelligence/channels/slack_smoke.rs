//! Real isolated PostgreSQL + mocked native HTTP; never live Slack/model evidence.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

pub async fn exercise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    connection: Uuid,
    admission: &Value,
    inbound: &Value,
    scope: &Value,
) -> anyhow::Result<()> {
    let authorize = json!({"scope":scope,"threadKey":inbound["threadKey"],"audienceProof":inbound["authenticationEvidence"]["audienceProof"]});
    assert_eq!(
        ok(state, "channel.authorize", authorize.clone()).await?["authorized"],
        true
    );
    for (key, value) in [
        ("members", json!(["U-smoke", "U-unmapped"])),
        ("members", json!([])),
        ("private", json!(false)),
        ("channelId", json!("C-wrong")),
    ] {
        let mut wrong = authorize.clone();
        wrong["audienceProof"][key] = value;
        assert_eq!(
            request(
                state,
                "channel.authorize",
                wrong,
                "channel.authorize",
                false
            )
            .await?
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let mut wrong = authorize.clone();
    wrong["threadKey"] = json!("T-smoke:C-smoke:999.1");
    assert_eq!(
        request(
            state,
            "channel.authorize",
            wrong,
            "channel.authorize",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let dispatched = calls.clone();
    let delivery_identity = Arc::new(std::sync::Mutex::new(None::<String>));
    let event = admission["eventId"].clone();
    let history=json!({"type":"input.requested","meta":{"id":"slack-native-input-event","deliveryIds":[event]},"data":{"requests":[
        {"requestId":"slack-question-1","kind":"question","prompt":"Which risk?","allowFreeform":true,"action":{"kind":"tool-call","callId":"slack-question-1","toolName":"ask_question","input":{}}},
        {"requestId":"slack-approval-1","kind":"tool-approval","prompt":"Approve?","action":{"kind":"tool-call","callId":"slack-approval-1","toolName":"system_workspace","input":{}}}
    ]}}).to_string()+"\n";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new()
        .route(
            "/eve/v1/session/native-broker-smoke/stream",
            axum::routing::get(move || {
                let history = history.clone();
                async move { history }
            }),
        )
        .route(
            "/eve/v1/session/native-broker-smoke",
            post(move |Json(body): Json<Value>| {
                let dispatched = dispatched.clone();
                let delivery_identity = delivery_identity.clone();
                async move {
                    assert_eq!(
                        body["inputResponses"],
                        json!([{"requestId":"slack-question-1","text":"Permission changes"}])
                    );
                    assert!(
                        body["deliveryId"]
                            .as_str()
                            .unwrap()
                            .starts_with("foundry-input:")
                    );
                    let delivery = body["deliveryId"].as_str().unwrap().to_owned();
                    let mut identity = delivery_identity.lock().unwrap();
                    if let Some(original) = identity.as_ref() {
                        assert_eq!(
                            original, &delivery,
                            "lost receipt must retain exact native delivery identity"
                        );
                    } else {
                        *identity = Some(delivery);
                    }
                    drop(identity);
                    let seen = dispatched.fetch_add(1, Ordering::SeqCst);
                    if seen == 0 {
                        (
                            StatusCode::BAD_GATEWAY,
                            Json(json!({"error":"mocked-lost-receipt"})),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"sessionId":"native-broker-smoke"})),
                        )
                    }
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let conversation = c::id(admission, "conversationId")?;
    let prior = studio_core::env::var("STUDIO_HARNESS_URL").ok();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_URL", format!("http://{address}"));
    }
    let mock_owner =
        mock_runtime_binding(state, conversation, &format!("http://{address}")).await?;
    for (request_id, protected) in [("slack-question-1", false), ("slack-approval-1", true)] {
        let text = format!("answer {request_id}: Permission changes");
        let mut message = inbound.clone();
        message["text"] = json!(text);
        message["providerMessageId"] = json!(format!("T-smoke:C-smoke:{request_id}"));
        message["bodyDigest"] = json!(hex::encode(sha2::Sha256::digest(text.as_bytes())));
        let admitted = ok(state, "channel.admit", message.clone()).await?;
        let args = json!({"eventId":admitted["eventId"],"leaseId":admitted["leaseId"],"connectionId":connection,"conversationId":conversation,"threadKey":inbound["threadKey"],"inputRequestId":request_id,"answer":"Permission changes","audienceProof":inbound["authenticationEvidence"]["audienceProof"]});
        assert_eq!(
            ok(state, "channel.pending", args.clone()).await?["pending"],
            true
        );
        let mut wrong = args.clone();
        wrong["threadKey"] = json!("T-smoke:C-smoke:999.1");
        assert_eq!(
            request(state, "channel.reply", wrong, "channel.reply", false)
                .await?
                .0,
            StatusCode::FORBIDDEN
        );
        if protected {
            assert_eq!(
                request(state, "channel.reply", args, "channel.reply", false)
                    .await?
                    .0,
                StatusCode::FORBIDDEN
            );
        } else {
            assert_eq!(
                request(state, "channel.reply", args.clone(), "channel.reply", false)
                    .await?
                    .0,
                StatusCode::SERVICE_UNAVAILABLE
            );
            assert_eq!(
                ok(state, "channel.reply", args.clone()).await?["sessionId"],
                "native-broker-smoke"
            );
            assert_eq!(
                ok(state, "channel.reply", args).await?["sessionId"],
                "native-broker-smoke"
            );
            let complete = json!({"id":admitted["eventId"],"leaseId":admitted["leaseId"],"state":"complete","receipt":{"sessionId":"native-broker-smoke","conversationId":conversation}});
            ok(state, "event.complete", complete).await?;
            assert_eq!(
                ok(state, "channel.admit", message).await?["completed"],
                true
            );
        }
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "same native delivery retried after a lost receipt; protected approval never posted"
    );
    let replies:i64=sqlx::query_scalar("SELECT count(*) FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND action='agent_input' AND state='complete'").bind(org).bind(actor).fetch_one(&state.pool).await?;
    assert_eq!(replies, 1);
    mock_owner.restore(state).await?;
    unsafe {
        match prior {
            Some(value) => std::env::set_var("STUDIO_HARNESS_URL", value),
            None => std::env::remove_var("STUDIO_HARNESS_URL"),
        };
    }
    server.abort();
    Ok(())
}

pub async fn shared_thread(
    state: &AppState,
    alice: Uuid,
    org: Uuid,
    resource: Uuid,
) -> anyhow::Result<()> {
    let bob = Uuid::new_v4();
    let connection = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Shared Slack smoke Bob')")
        .bind(bob)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(bob)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, resource, bob)
        .await?;
    tx.commit().await?;
    unsafe {
        std::env::set_var("STUDIO_CHANNEL_CONNECTIONS_JSON",json!([{"connectionId":connection,"organizationId":org,"provider":"slack","providerWorkspace":"T-smoke","resourceId":resource,"quietSeconds":0}]).to_string());
    }
    let context = super::super::super::browser_context(state, alice, org, None).await?;
    for (member, actor) in [("U-alice", alice), ("U-bob", bob)] {
        channels::execute(state,&context,"channelbinding.create",json!({"connectionId":connection,"provider":"slack","providerWorkspace":"T-smoke","externalMemberId":member,"actorId":actor,"resourceId":resource})).await?;
    }
    let make = |member: &str, id: &str, starting: bool| {
        let text = format!("Shared thread {member}");
        json!({"connectionId":connection,"provider":"slack","providerWorkspace":"T-smoke","externalMemberId":member,"threadKey":"T-smoke:C-shared:456.1","providerMessageId":id,"bodyDigest":hex::encode(sha2::Sha256::digest(text.as_bytes())),"text":text,"authenticationEvidence":{"verifiedSlackSignature":true,"workspaceId":"T-smoke","explicitMention":starting,"isThreadReply":!starting,"audienceProof":{"workspaceId":"T-smoke","channelId":"C-shared","private":true,"members":["U-alice","U-bob"]}}})
    };
    let first = ok(
        state,
        "channel.admit",
        make("U-alice", "T-smoke:C-shared:456.1", true),
    )
    .await?;
    let conversation = c::id(&first, "conversationId")?;
    ok(state,"channel.bind",json!({"id":first["eventId"],"leaseId":first["leaseId"],"conversationId":conversation,"connectionId":connection,"threadKey":"T-smoke:C-shared:456.1","sessionId":"shared-native-original"})).await?;
    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_conversations WHERE org_id=$1 AND thread_id=$2",
    )
    .bind(org)
    .bind(resource)
    .fetch_one(&state.pool)
    .await?;
    let second = ok(
        state,
        "channel.admit",
        make("U-bob", "T-smoke:C-shared:456.2", false),
    )
    .await?;
    assert_eq!(second["conversationId"], first["conversationId"]);
    assert_eq!(second["context"]["actorId"], bob.to_string());
    assert_eq!(second["context"]["initiatingActorId"], alice.to_string());
    let after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_conversations WHERE org_id=$1 AND thread_id=$2",
    )
    .bind(org)
    .bind(resource)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(
        before, after,
        "authorized teammate reply cannot create a replacement conversation"
    );
    let session: String =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(session, "shared-native-original");
    Ok(())
}
