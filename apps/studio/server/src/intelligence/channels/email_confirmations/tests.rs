use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

async fn browser(
    state: &AppState,
    actor: Uuid,
    path: &str,
    body: Option<Value>,
    csrf: bool,
) -> (StatusCode, Value) {
    browser_headers(
        state,
        actor,
        path,
        body,
        csrf,
        Some(&state.config.public_origin),
        true,
    )
    .await
}

async fn browser_headers(
    state: &AppState,
    actor: Uuid,
    path: &str,
    body: Option<Value>,
    csrf: bool,
    origin: Option<&str>,
    authenticated: bool,
) -> (StatusCode, Value) {
    let mut state = state.clone();
    let mut config = (*state.config).clone();
    config.smoke_token = Some("fixture".into());
    state.config = std::sync::Arc::new(config);
    let token = "a".repeat(43);
    let session = Uuid::new_v4();
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    sqlx::query("DELETE FROM browser_sessions WHERE session_hash=$1")
        .bind(&hash)
        .execute(&state.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'fixture','smoke',now()+interval '1 hour')")
            .bind(session).bind(actor).bind(&hash).execute(&state.pool).await.unwrap();
    let cookie = format!(
        "studio-session-{}={token}",
        &hex::encode(Sha256::digest(state.config.public_origin.as_bytes()))[..12]
    );
    let mut request = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path);
    if authenticated {
        request = request.header("cookie", cookie);
    }
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    if csrf {
        request = request.header("x-studio-csrf", "fixture");
    }
    let response = router()
        .with_state(state.clone())
        .oneshot(
            request
                .header("content-type", "application/json")
                .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub(in crate::intelligence) async fn exercise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
    connection: Uuid,
    after: i64,
) -> anyhow::Result<()> {
    let text = "A spoofable email must wait for its member to confirm this exact text.";
    let inbound = |uid: i64, thread: &str| json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"owner@example.com","threadKey":thread,"providerMessageId":format!("42:{uid}"),"bodyDigest":hex::encode(Sha256::digest(text.as_bytes())),"text":text,"authenticationEvidence":{"trustedMta":"mx.example.com","dmarcAlignedPass":true,"messageId":thread,"uidValidity":42,"uid":uid}});
    let raw = inbound(after + 1, "<same-domain-spoof@example.com>");
    assert!(
        super::super::admit(state, raw.clone()).await.is_err(),
        "DMARC and mapped From cannot mint an actor session"
    );
    let legacy = crate::integrations::conversations::ensure_isolated(
        state,
        actor,
        org,
        Some(resource),
        None,
        "legacy-email-fixture",
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    crate::intelligence::events::admit_channel_in_tx(
        state,
        &mut tx,
        org,
        connection,
        "email",
        "inbox@example.com",
        "owner@example.com",
        resource,
        "legacy-email",
    )
    .await?;
    crate::intelligence::events::correlate_channel_in_tx(
        &mut tx,
        org,
        connection,
        "inbox@example.com",
        "legacy-email",
        legacy,
    )
    .await?;
    tx.commit().await?;
    assert!(super::super::channel_context(state,&json!({"connectionId":connection,"threadKey":"legacy-email","conversationId":legacy,"actorId":actor})).await.is_err(),"legacy unconfirmed email context is fenced");
    let count_before: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_conversations")
        .fetch_one(&state.pool)
        .await?;
    let stage_input = |input: Value, after_uid: i64| json!({"connectionId":connection,"providerWorkspace":"inbox@example.com","threadKey":input["threadKey"],"afterUid":after_uid,"input":input,"subject":"Exact proposed request","replyTo":input["authenticationEvidence"]["messageId"]});
    let staged = stage(state, stage_input(raw.clone(), after)).await?;
    let id = staged["confirmationId"].as_str().unwrap().parse::<Uuid>()?;
    assert_eq!(staged["afterUid"], after + 1);
    assert!(staged["auth"].is_null());
    let count_after: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_conversations")
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(
        count_before, count_after,
        "staging must not create actor context"
    );
    assert_eq!(
        stage(state, stage_input(raw.clone(), after)).await?["confirmationId"],
        staged["confirmationId"]
    );
    let mut altered = raw.clone();
    altered["text"] = json!("changed");
    altered["bodyDigest"] = json!(hex::encode(Sha256::digest(b"changed")));
    assert!(stage(state, stage_input(altered, after)).await.is_err());
    let ready_args = json!({"connectionId":connection});
    assert_eq!(ready(state, &ready_args).await?["emails"], json!([]));
    let path = format!("/api/v1/email-confirmations/{id}");
    let row = sqlx::query("SELECT digest FROM email_confirmations WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    let decision = json!({"digest":row.get::<String,_>("digest"),"decision":"confirm"});
    let (status, listing) = browser(state, actor, "/api/v1/email-confirmations", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listing["emails"].as_array().unwrap().len(), 1);
    assert!(
        ready(state, &ready_args).await?["emails"]
            .as_array()
            .unwrap()
            .is_empty(),
        "GET cannot confirm"
    );
    assert_eq!(
        browser(state, actor, &path, Some(decision.clone()), false)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    for origin in [None, Some("https://other.example")] {
        assert_eq!(
            browser_headers(
                state,
                actor,
                &path,
                Some(decision.clone()),
                true,
                origin,
                true
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        browser_headers(
            state,
            actor,
            &path,
            Some(decision.clone()),
            true,
            Some(&state.config.public_origin),
            false
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let stranger = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other account')")
        .bind(stranger)
        .execute(&state.pool)
        .await?;
    assert_eq!(
        browser(state, stranger, &path, Some(decision.clone()), true)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        browser(
            state,
            actor,
            &path,
            Some(json!({"digest":"wrong","decision":"confirm"})),
            true
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        browser(state, actor, &path, Some(decision.clone()), true)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        browser(state, actor, &path, Some(decision), true).await.0,
        StatusCode::OK
    );
    let envelope = ready(state, &ready_args).await?["emails"][0].clone();
    assert_eq!(envelope["replyTo"], "<same-domain-spoof@example.com>");
    assert_eq!(envelope["subject"], "Exact proposed request");
    let mut wrong = envelope["input"].clone();
    wrong["text"] = json!("different command");
    wrong["bodyDigest"] = json!(hex::encode(Sha256::digest(b"different command")));
    assert!(super::super::admit(state, wrong).await.is_err());
    let expired = Uuid::new_v4();
    sqlx::query("INSERT INTO email_confirmations(id,org_id,connection_id,binding_id,actor_id,resource_id,uid_validity,uid,envelope,digest,binding_epoch,created_at,expires_at) SELECT $2,org_id,connection_id,binding_id,actor_id,resource_id,uid_validity,uid+10000,envelope,digest,binding_epoch,now()-interval '1 hour',now()-interval '45 minutes' FROM email_confirmations WHERE id=$1")
            .bind(id).bind(expired).execute(&state.pool).await?;
    let digest: String = sqlx::query_scalar("SELECT digest FROM email_confirmations WHERE id=$1")
        .bind(expired)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(
        browser(
            state,
            actor,
            &format!("/api/v1/email-confirmations/{expired}"),
            Some(json!({"digest":digest,"decision":"confirm"})),
            true
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let admitted = super::super::admit(state, envelope["input"].clone()).await?;
    assert_eq!(admitted["accepted"], true);
    let binding = json!({"id":admitted["eventId"],"leaseId":admitted["leaseId"],"conversationId":admitted["conversationId"],"connectionId":connection,"threadKey":envelope["input"]["threadKey"],"sessionId":"email-native-session"});
    let completion = json!({"id":admitted["eventId"],"leaseId":admitted["leaseId"],"state":"complete","receipt":{"sessionId":"email-native-session","conversationId":admitted["conversationId"]}});
    crate::intelligence::runtime_affinity::smoke::refuse_foreign_ingress(
        state,
        &binding,
        &completion,
    )
    .await?;
    let stored: Uuid = sqlx::query_scalar("SELECT event_id FROM email_confirmations WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(admitted["eventId"], stored.to_string());
    assert!(
        super::super::admit(state, envelope["input"].clone())
            .await
            .is_err(),
        "a concurrent claim cannot dispatch twice"
    );
    assert!(
        ready(state, &ready_args).await?["emails"]
            .as_array()
            .unwrap()
            .is_empty(),
        "claimed or uncertain delivery cannot loop through the new-message queue"
    );
    // A successful decision survives its decision deadline and a scheduler outage.
    let delayed_id = Uuid::new_v4();
    let mut delayed_input = envelope["input"].clone();
    delayed_input
        .as_object_mut()
        .unwrap()
        .remove("confirmationId");
    delayed_input["providerMessageId"] = json!(format!("42:{}", after + 10002));
    delayed_input["authenticationEvidence"]["uid"] = json!(after + 10002);
    let delayed_envelope =
        json!({"input":delayed_input,"subject":"Delayed dispatch","replyTo":envelope["replyTo"]});
    sqlx::query("INSERT INTO email_confirmations(id,org_id,connection_id,binding_id,actor_id,resource_id,uid_validity,uid,envelope,digest,binding_epoch,created_at,expires_at,state,confirmed_at) SELECT $2,org_id,connection_id,binding_id,actor_id,resource_id,uid_validity,$3,$4,$5,binding_epoch,now()-interval '1 hour',now()-interval '45 minutes','confirmed',now()-interval '46 minutes' FROM email_confirmations WHERE id=$1")
        .bind(id).bind(delayed_id).bind(after+10002).bind(&delayed_envelope).bind(c::digest(&delayed_envelope)?).execute(&state.pool).await?;
    let delayed = ready(state, &ready_args).await?["emails"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["input"]["confirmationId"] == delayed_id.to_string())
        .unwrap()
        .clone();
    let delayed_admitted = super::super::admit(state, delayed["input"].clone()).await?;
    assert_eq!(delayed_admitted["accepted"], true);
    sqlx::query("UPDATE intelligence_events SET state='complete',lease_until=NULL WHERE id=$1")
        .bind(c::id(&delayed_admitted, "eventId")?)
        .execute(&state.pool)
        .await?;
    let conversation = c::id(&admitted, "conversationId")?;
    super::super::channel_context(state,&json!({"connectionId":connection,"threadKey":envelope["input"]["threadKey"],"conversationId":conversation,"actorId":actor})).await?;
    // More than 100 completed messages do not consume the active-work budget.
    let message_id = "<confirmed-reply@example.com>";
    let mut tx = state.pool.begin().await?;
    let sent = crate::intelligence::events::enqueue_in_tx(
        &mut tx,
        org,
        &crate::intelligence::events::Envelope {
            resource_id: resource,
            producer: "system-agent:human-channel".into(),
            operation_id: "confirmation-thread-reply".into(),
            direction: "outbox".into(),
            kind: "channel.message".into(),
            connection_id: Some(connection),
            provider_message_id: None,
            thread_key: Some(envelope["input"]["threadKey"].as_str().unwrap().into()),
            body_digest: None,
            payload: json!({"provider":"email","recipient":"owner@example.com"}),
        },
    )
    .await?;
    sqlx::query("UPDATE intelligence_events SET state='complete',receipt=$2 WHERE id=$1")
        .bind(c::id(&sent, "id")?)
        .bind(json!({"messageId":message_id}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut reply = inbound(after + 2, message_id);
    reply["authenticationEvidence"]["messageId"] = json!("<follow-up@example.com>");
    let next = stage(state, stage_input(reply, after + 1)).await?;
    let next_id = c::id(&next, "confirmationId")?;
    let row = sqlx::query("SELECT envelope,digest FROM email_confirmations WHERE id=$1")
        .bind(next_id)
        .fetch_one(&state.pool)
        .await?;
    let next_envelope: Value = row.get("envelope");
    assert_eq!(
        next_envelope["input"]["threadKey"], envelope["input"]["threadKey"],
        "actual outbound Message-ID resolves to the original authorized thread"
    );
    let _ = super::respond(
        State(state.clone()),
        CurrentUser {
            user_id: actor,
            session_id: Uuid::new_v4(),
        },
        Path(next_id),
        Json(Decision {
            digest: row.get("digest"),
            decision: "confirm".into(),
        }),
    )
    .await?;
    let mut next_input = next_envelope["input"].clone();
    next_input["confirmationId"] = json!(next_id);
    let next_admission = super::super::admit(state, next_input).await?;
    assert_eq!(next_admission["conversationId"], conversation.to_string());
    sqlx::query("UPDATE intelligence_events SET state='complete',lease_until=NULL WHERE id=$1")
        .bind(c::id(&next_admission, "eventId")?)
        .execute(&state.pool)
        .await?;
    let mut last = after + 2;
    for _ in 0..101 {
        let uid = last + 1;
        let staged = stage(
            state,
            stage_input(inbound(uid, "<normal-throughput@example.com>"), last),
        )
        .await?;
        let id = c::id(&staged, "confirmationId")?;
        let digest: String =
            sqlx::query_scalar("SELECT digest FROM email_confirmations WHERE id=$1")
                .bind(id)
                .fetch_one(&state.pool)
                .await?;
        let _ = super::respond(
            State(state.clone()),
            CurrentUser {
                user_id: actor,
                session_id: Uuid::new_v4(),
            },
            Path(id),
            Json(Decision {
                digest,
                decision: "confirm".into(),
            }),
        )
        .await?;
        let value =
            sqlx::query_scalar::<_, Value>("SELECT envelope FROM email_confirmations WHERE id=$1")
                .bind(id)
                .fetch_one(&state.pool)
                .await?;
        let mut input = value["input"].clone();
        input["confirmationId"] = json!(id);
        let result = super::super::admit(state, input).await?;
        assert_eq!(
            result["accepted"], true,
            "completed messages must not exhaust admission"
        );
        sqlx::query("UPDATE intelligence_events SET state='complete',lease_until=NULL WHERE id=$1")
            .bind(c::id(&result, "eventId")?)
            .execute(&state.pool)
            .await?;
        last = uid;
    }
    // An upgrade-suppressed legacy UID cannot block later mail or be dispatched again.
    let retired_uid = last + 1;
    sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,connection_id,payload_hash,payload,state) VALUES($1,$2,$3,'system-agent:channel:email','legacy-retired','inbox','channel.message',$4,'fixture',$5,'suppressed')")
        .bind(Uuid::new_v4()).bind(org).bind(resource).bind(connection)
        .bind(json!({"authenticationEvidence":{"uidValidity":42,"uid":retired_uid}})).execute(&state.pool).await?;
    let retired = stage(
        state,
        stage_input(inbound(retired_uid, "<retired@example.com>"), last),
    )
    .await?;
    assert_eq!(retired["alreadyProcessed"], true);
    assert!(retired.get("confirmationId").is_none());
    last = retired_uid;
    // Unresolved work remains bounded independently of terminal receipt retention.
    for _ in 0..20 {
        let uid = last + 1;
        let staged = stage(
            state,
            stage_input(inbound(uid, "<pending@example.com>"), last),
        )
        .await?;
        assert!(staged["confirmationId"].is_string());
        last = uid;
    }
    assert_eq!(
        stage(
            state,
            stage_input(inbound(last + 1, "<overflow@example.com>"), last)
        )
        .await?["rejection"],
        "confirmation-limit"
    );
    // Revocation/re-enrollment deliberately reuses the binding ID. Its epoch must not.
    let context = crate::intelligence::browser_context(state, actor, org, Some(resource)).await?;
    let binding: Uuid =
        sqlx::query_scalar("SELECT binding_id FROM email_confirmations WHERE id=$1")
            .bind(id)
            .fetch_one(&state.pool)
            .await?;
    let rebind = json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"owner@example.com","actorId":actor,"resourceId":resource});
    super::super::execute(
        state,
        &context,
        "channelbinding.revoke",
        json!({"id":binding}),
    )
    .await?;
    let rebound =
        super::super::execute(state, &context, "channelbinding.create", rebind.clone()).await?;
    assert_eq!(rebound["id"], binding.to_string());
    assert!(
        super::super::admit(state, envelope["input"].clone())
            .await
            .is_err()
    );
    assert!(super::super::channel_context(state,&json!({"connectionId":connection,"threadKey":envelope["input"]["threadKey"],"conversationId":conversation,"actorId":actor})).await.is_err(),"native authority cannot revive across a binding epoch");
    // More than the global quota of abandoned confirmations must not permanently fill it.
    for _ in 0..101 {
        let uid = last + 1;
        let staged = stage(
            state,
            stage_input(inbound(uid, "<abandoned@example.com>"), last),
        )
        .await?;
        let pending_id = c::id(&staged, "confirmationId")?;
        let digest: String =
            sqlx::query_scalar("SELECT digest FROM email_confirmations WHERE id=$1")
                .bind(pending_id)
                .fetch_one(&state.pool)
                .await?;
        let _ = super::respond(
            State(state.clone()),
            CurrentUser {
                user_id: actor,
                session_id: Uuid::new_v4(),
            },
            Path(pending_id),
            Json(Decision {
                digest,
                decision: "confirm".into(),
            }),
        )
        .await?;
        let mut prior: Value =
            sqlx::query_scalar("SELECT envelope FROM email_confirmations WHERE id=$1")
                .bind(pending_id)
                .fetch_one(&state.pool)
                .await?;
        prior["input"]["confirmationId"] = json!(pending_id);
        super::super::execute(
            state,
            &context,
            "channelbinding.revoke",
            json!({"id":binding}),
        )
        .await?;
        super::super::execute(state, &context, "channelbinding.create", rebind.clone()).await?;
        assert!(
            super::super::admit(state, prior["input"].clone())
                .await
                .is_err(),
            "superseded confirmation never revives"
        );
        assert!(
            ready(state, &ready_args).await?["emails"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        last = uid;
    }
    // Superseded pending rows cannot consume the list's LIMIT before filtering.
    for _ in 0..5 {
        for _ in 0..20 {
            let staged = stage(
                state,
                stage_input(inbound(last + 1, "<old-pending@example.com>"), last),
            )
            .await?;
            assert!(staged["confirmationId"].is_string());
            last += 1;
        }
        super::super::execute(
            state,
            &context,
            "channelbinding.revoke",
            json!({"id":binding}),
        )
        .await?;
        super::super::execute(state, &context, "channelbinding.create", rebind.clone()).await?;
    }
    let final_pending = stage(
        state,
        stage_input(inbound(last + 1, "<still-available@example.com>"), last),
    )
    .await?;
    assert!(
        final_pending["confirmationId"].is_string(),
        "superseded work releases the global quota"
    );
    let (status, listed) = browser(state, actor, "/api/v1/email-confirmations", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["emails"].as_array().unwrap().len(), 1);
    assert_eq!(
        listed["emails"][0]["id"], final_pending["confirmationId"],
        "new requests remain visible after superseded pending rows"
    );
    let current_id = c::id(&final_pending, "confirmationId")?;
    let current_digest: String =
        sqlx::query_scalar("SELECT digest FROM email_confirmations WHERE id=$1")
            .bind(current_id)
            .fetch_one(&state.pool)
            .await?;
    let _ = super::respond(
        State(state.clone()),
        CurrentUser {
            user_id: actor,
            session_id: Uuid::new_v4(),
        },
        Path(current_id),
        Json(Decision {
            digest: current_digest,
            decision: "confirm".into(),
        }),
    )
    .await?;
    let current_ready = ready(state, &ready_args).await?;
    assert_eq!(current_ready["emails"].as_array().unwrap().len(), 1);
    assert_eq!(
        current_ready["emails"][0]["input"]["confirmationId"],
        current_id.to_string(),
        "superseded confirmed rows must not occupy the dispatch page"
    );
    // Superseded no-event records are terminal for retention even when SQL joins are NULL.
    let active: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM email_confirmations c LEFT JOIN intelligence_events e ON e.id=c.event_id LEFT JOIN intelligence_channel_bindings b ON b.id=c.binding_id WHERE c.connection_id=$1 AND {ACTIVE}"))
        .bind(connection).fetch_one(&state.pool).await?;
    assert_eq!(
        active, 2,
        "only current pending and the original uncertain lease consume active capacity"
    );

    let terminal: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM email_confirmations c LEFT JOIN intelligence_events e ON e.id=c.event_id LEFT JOIN intelligence_channel_bindings b ON b.id=c.binding_id WHERE c.connection_id=$1 AND NOT {ACTIVE}"))
        .bind(connection).fetch_one(&state.pool).await?;
    assert!(
        terminal >= 101,
        "superseded rows remain eligible for bounded receipt cleanup"
    );

    Ok(())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_email_confirmation_boundary() -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated("email_confirmation",|pool|async move {
            let config=crate::config::Config { local_auth:Default::default(),federation:Default::default(),bind:"127.0.0.1:0".parse()?,database_url:std::env::var("TEST_DATABASE_URL")?,public_origin:"http://localhost".into(),web_dir:"web/dist".into(),google_client_id:None,google_client_secret:None,bootstrap_subject:None,installation:"email-proof".into(),smoke_token:Some("fixture".into()),local_container:false,agent_oauth_clients:vec![],harness_service_secret:Some("x".repeat(32)),design_index_organizations:vec![] };
            let state=AppState {pool:pool.clone(),config:std::sync::Arc::new(config),authz:std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?)};
            let actor=Uuid::new_v4();let resource=Uuid::new_v4();let connection=Uuid::new_v4();
            let mut tx=pool.begin().await?;sqlx::query("INSERT INTO users(id,name) VALUES($1,'Email owner')").bind(actor).execute(&mut *tx).await?;
            let org=state.authz.bootstrap_org_in_tx(&mut tx,actor).await?;
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)").bind(resource).bind(org).bind(actor).execute(&mut *tx).await?;tx.commit().await?;
            unsafe {std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET","x".repeat(32));std::env::set_var("STUDIO_CHANNEL_CONNECTIONS_JSON",json!([{"connectionId":connection,"organizationId":org,"provider":"email","providerWorkspace":"inbox@example.com","resourceId":resource,"trustedMta":"mx.example.com"}]).to_string());std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":"fixture","projectId":"chief","runtimeUrl":"http://127.0.0.1:17511","applicationId":"system-agent","revision":"fixture"}}).to_string());}
            let context=crate::intelligence::browser_context(&state,actor,org,Some(resource)).await?;
            super::super::execute(&state,&context,"channelbinding.create",json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"owner@example.com","actorId":actor,"resourceId":resource})).await?;
            exercise(&state,actor,org,resource,connection,0).await
        }).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_email_confirmation_upgrade_suppresses_legacy_work() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::empty("email_upgrade", 2).await?;
    let pool = schema.pool();
    let result = async {
        for migration in studio_db::MIGRATOR.iter().filter(|m| m.version < 55) {
            sqlx::raw_sql(&migration.sql).execute(&pool).await?;
        }
        let actor = Uuid::new_v4();
        let org = Uuid::new_v4();
        let resource = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Fixture')")
            .bind(actor).execute(&pool).await?;
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Fixture',$2)")
            .bind(org).bind(org.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,NULL,'thread',$3)")
            .bind(resource).bind(org).bind(actor).execute(&pool).await?;
        for (direction, producer, provider, status) in [
            ("inbox", "system-agent:channel:email", "email", "queued"),
            ("outbox", "system-agent", "email", "leased"),
            ("outbox", "system-agent", "email", "unknown"),
            ("outbox", "system-agent", "email", "complete"),
        ] {
            sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload,state,receipt) VALUES($1,$2,$3,$4,$5,$6,'channel.message','fixture',$7,$8,$9)")
                .bind(Uuid::new_v4()).bind(org).bind(resource).bind(producer)
                .bind(Uuid::new_v4().to_string()).bind(direction)
                .bind(json!({"provider":provider})).bind(status)
                .bind(json!({"priorEvidence":"preserved"})).execute(&pool).await?;
        }
        let migration = studio_db::MIGRATOR.iter().find(|m| m.version == 55).unwrap();
        sqlx::raw_sql(&migration.sql).execute(&pool).await?;
        let rows = sqlx::query("SELECT state,receipt,payload FROM intelligence_events").fetch_all(&pool).await?;
        let mut suppressed = 0;
        for row in rows {
            let receipt: Value = row.get("receipt");
            assert_eq!(receipt["priorEvidence"], "preserved");
            let status: String = row.get("state");
            if status == "suppressed" {
                suppressed += 1;
                assert_eq!(receipt["deliveryConfirmed"], false);
                assert_eq!(receipt["suppressedReason"], "email-confirmation-required");
            } else {
                assert_eq!(status, "complete");
                assert!(receipt.get("suppressedReason").is_none());
            }
        }
        assert_eq!(suppressed, 3, "only unresolved legacy email is retired");
        Ok::<_, anyhow::Error>(())
    }.await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}
