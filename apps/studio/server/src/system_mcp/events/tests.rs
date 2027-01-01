use super::*;
use axum::{Json, Router, extract::State, http::HeaderMap, http::StatusCode, routing::post};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sqlx::PgPool;
use std::sync::Mutex;

type Seen = Arc<Mutex<Vec<(HeaderMap, Value, Vec<u8>)>>>;

fn config() -> crate::config::Config {
    crate::config::Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:0".parse().unwrap(),
        database_url: "test-only".into(),
        public_origin: "http://localhost".into(),
        web_dir: "/nonexistent".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "mcp-events".into(),
        smoke_token: None,
        local_container: false,
        agent_oauth_clients: vec![],
        harness_service_secret: None,
    }
}

pub(crate) async fn state_for(pool: PgPool) -> anyhow::Result<AppState> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-studio-test-secret-for-column-sealing",
            );
        }
    }
    Ok(AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool,
        config: Arc::new(config()),
    })
}

fn secret() -> String {
    format!("whsec_{}", STANDARD.encode([5u8; 32]))
}

pub(super) fn some_grant() -> Grant {
    Grant {
        id: Uuid::new_v4(),
        actor_id: Uuid::new_v4(),
        org_id: Uuid::new_v4(),
        project_id: Uuid::new_v4(),
        client_id: "other".into(),
    }
}

fn params(event: &str, arguments: Value, url: &str, secret: &str) -> Value {
    json!({"name": event, "arguments": arguments, "delivery": {"mode": "webhook", "url": url, "secret": secret}})
}

/// A subscriber callback: records and echoes verification challenges (unless told not to),
/// records every event and answers it with the next scripted status (200 once the script ends).
#[derive(Clone, Default)]
pub(super) struct Callback {
    echo: bool,
    pub(super) statuses: Arc<Mutex<Vec<u16>>>,
    pub(super) seen: Seen,
    pub(super) challenges: Arc<std::sync::atomic::AtomicUsize>,
    pub(super) verifications: Seen,
    /// Batch calls as they arrived; their events are also in `seen`.
    pub(super) batches: Seen,
}

async fn callback(
    State(callback): State<Callback>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    let body: Value = serde_json::from_slice(&raw).unwrap_or_default();
    if body["type"] == "verification" {
        callback
            .challenges
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        callback
            .verifications
            .lock()
            .unwrap()
            .push((headers, body.clone(), raw.to_vec()));
        let challenge = if callback.echo {
            body["challenge"].clone()
        } else {
            json!("wrong")
        };
        return (StatusCode::OK, Json(json!({"challenge": challenge})));
    }
    // A batch is several events in one call: each is recorded as it would arrive alone, with
    // the batch's headers and bytes, and the call itself in `batches`.
    if body["name"] == super::batch::BATCH {
        callback
            .batches
            .lock()
            .unwrap()
            .push((headers.clone(), body.clone(), raw.to_vec()));
        let mut seen = callback.seen.lock().unwrap();
        for event in body["events"].as_array().into_iter().flatten() {
            seen.push((headers.clone(), event.clone(), raw.to_vec()));
        }
    } else {
        callback
            .seen
            .lock()
            .unwrap()
            .push((headers, body, raw.to_vec()));
    }
    let mut statuses = callback.statuses.lock().unwrap();
    let status = if statuses.is_empty() {
        200
    } else {
        statuses.remove(0)
    };
    (StatusCode::from_u16(status).unwrap(), Json(json!({})))
}

pub(super) async fn listen(echo: bool) -> (String, Callback) {
    let state = Callback {
        echo,
        ..Default::default()
    };
    let app = Router::new()
        .route("/hook", post(callback))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}/hook"), state)
}

/// A failed proposer read still sends the waiting proposal, without `proposedBy`.
#[test]
fn a_failed_proposer_read_still_sends_the_proposal() {
    let id = Uuid::new_v4();
    let listed = json!({"revision":"r","document":{"id":id,"standing":"proposed","title":"T"},"decider":true});
    let mut status = listed.clone();
    super::sweep::read_in_full(
        &mut status,
        Err(AppError::Conflict("storage unavailable".into())),
        id,
    );
    assert_eq!(status, listed, "the listed status is kept");
    let key = observe::DecisionKey::of(&status);
    assert_eq!(observe::DecisionKey::changes(None, &key), vec!["requested"]);
    let data = observe::decision_payload("requested", &status);
    assert!(data.get("proposedBy").is_none(), "{data}");
    assert_eq!(data["canDecide"], true);
    assert_eq!(data["untrusted"], json!(["title"]));
    let mut read = listed;
    super::sweep::read_in_full(
        &mut read,
        Ok(
            json!({"document":{"id":id,"standing":"proposed","title":"T"},"proposedBy":{"actor":"Person B","at":"2026-11-05T10:00:00Z"}}),
        ),
        id,
    );
    assert_eq!(read["decider"], true);
    assert_eq!(
        observe::decision_payload("requested", &read)["proposedBy"]["actor"],
        "Person B"
    );
}

#[test]
fn subscription_ids_are_deterministic_per_grant_url_event_and_arguments() {
    let grant = Uuid::new_v4();
    let url = "https://hooks.example/cb";
    let args = json!({"threadId": Uuid::nil()});
    let id = subscription_id(grant, url, THREAD_UPDATED, &args);
    assert!(id.starts_with("sub_") && id.len() == 36);
    assert_eq!(id, subscription_id(grant, url, THREAD_UPDATED, &args));
    assert_ne!(
        id,
        subscription_id(Uuid::new_v4(), url, THREAD_UPDATED, &args)
    );
    assert_ne!(
        id,
        subscription_id(grant, "https://hooks.example/other", THREAD_UPDATED, &args)
    );
    assert_ne!(id, subscription_id(grant, url, DISCOVERY_UPDATED, &args));
    assert_ne!(id, subscription_id(grant, url, THREAD_UPDATED, &json!({})));
    // Spelling a UUID differently still names the same subscription.
    let offer = offer(THREAD_UPDATED).unwrap();
    let upper = arguments(
        offer,
        &json!({"arguments":{"threadId":"6C1B1F2E-0000-4000-8000-000000000001"}}),
    )
    .unwrap();
    let lower = arguments(
        offer,
        &json!({"arguments":{"threadId":"6c1b1f2e-0000-4000-8000-000000000001"}}),
    )
    .unwrap();
    assert_eq!(upper.canonical(offer, None), lower.canonical(offer, None));
    // A named project is stored by ID after the resource, however it was named.
    assert_eq!(
        upper.canonical(offer, Some(Uuid::nil())),
        json!({"threadId": "6c1b1f2e-0000-4000-8000-000000000001", "project": Uuid::nil()})
    );
    assert_ne!(
        event_id("sub_a", Uuid::nil(), 1, "started"),
        event_id("sub_a", Uuid::nil(), 2, "started")
    );
}

#[test]
fn every_event_is_listed_for_webhook_delivery() {
    let listed = definitions();
    let names: Vec<_> = listed["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            DISCOVERY_UPDATED,
            THREAD_UPDATED,
            DECISION_REQUESTED,
            MESSAGE_UPDATED,
            super::THREAD_ACTIVITY,
            SETUP_UPDATED
        ]
    );
    for (event, list) in listed["events"].as_array().unwrap().iter().zip([
        "read discovery/<invocationId>",
        "read threads",
        "read knowledge?standing=proposed",
    ]) {
        assert_eq!(event["delivery"], json!(["webhook"]));
        assert_eq!(event["inputSchema"]["additionalProperties"], false);
        assert!(event["payloadSchema"]["properties"]["readWith"].is_object());
        assert!(event["payloadSchema"]["properties"].get("next").is_none());
        // What the event is and when it fires, and a fact for a task woken without its data.
        let description = event["description"].as_str().unwrap();
        assert!(
            description.contains(&format!(
                "The event data may be missing when a task wakes; {list}"
            )),
            "{description}"
        );
        for instruction in [
            "tell the person",
            "Only when",
            "show_decision",
            "answer it:",
            "call ",
        ] {
            assert!(
                !description.contains(instruction),
                "{instruction} in {description}"
            );
        }
    }
    let read_thread = listed["events"][1]["payloadSchema"]["properties"]["readWith"]["description"]
        .as_str()
        .unwrap();
    assert!(
        read_thread.contains("its pull request, its change and its media")
            && read_thread.contains("show them to the person"),
        "a finished thread's media reach the person: {read_thread}"
    );
    let decision = &listed["events"][2];
    assert_eq!(
        decision["payloadSchema"]["required"],
        json!(["documentId", "change", "standing"])
    );
    assert_eq!(
        decision["payloadSchema"]["properties"]["change"]["enum"],
        json!(["requested", "accepted", "rejected", "withdrawn"])
    );
    assert!(decision["payloadSchema"]["properties"]["proposedBy"].is_object());
    let setup = listed["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["name"] == SETUP_UPDATED)
        .unwrap();
    // What happens on a followed thread names its kinds, and is read back from the thread.
    let activity = &listed["events"][4];
    assert_eq!(activity["name"], super::THREAD_ACTIVITY);
    assert_eq!(
        activity["payloadSchema"]["properties"]["change"]["enum"],
        json!(super::activity::KINDS)
    );
    assert!(
        activity["description"]
            .as_str()
            .unwrap()
            .contains("read threads/<threadId>/conversation"),
        "{activity}"
    );
    assert!(
        setup["payloadSchema"]["properties"]["step"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!(crate::system_mcp::setup::SIGNALS_HANDOFF)),
        "{setup}"
    );
    let read_setup = setup["payloadSchema"]["properties"]["readWith"]["description"]
        .as_str()
        .unwrap();
    assert!(
        read_setup.contains("read source to see anything still missing"),
        "setup.updated carries its agent hint in readWith, not summary: {read_setup}"
    );
    // The public argument is the path's documentId; the read takes it as id.
    let offer = offer(DECISION_REQUESTED).unwrap();
    assert_eq!((offer.argument, offer.args_key), ("documentId", "id"));
}

#[tokio::test]
async fn subscribe_refuses_invalid_requests_before_any_state_changes() -> anyhow::Result<()> {
    // No database: the verification cache read fails fast and every callback is challenged.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://localhost/unused")?;
    let state = state_for(pool).await?;
    let grant = some_grant();
    let production = Sender::default();
    let url = "https://hooks.example/cb";
    let cases = [
        (json!({"delivery":{}}), "name is required"),
        (
            params("session.updated", json!({}), url, &secret()),
            "unknown event",
        ),
        (
            params(THREAD_UPDATED, json!({"task":"x"}), url, &secret()),
            "unknown argument task",
        ),
        (
            params(THREAD_UPDATED, json!({"threadId":"nope"}), url, &secret()),
            "must be a UUID",
        ),
        (
            params(THREAD_UPDATED, json!([]), url, &secret()),
            "must be an object",
        ),
        (
            json!({"name":THREAD_UPDATED,"delivery":{"mode":"sse","url":url}}),
            "only webhook",
        ),
        (
            params(
                THREAD_UPDATED,
                json!({}),
                "http://hooks.example/cb",
                &secret(),
            ),
            "https",
        ),
        (
            params(THREAD_UPDATED, json!({}), "not a url", &secret()),
            "invalid callback URL",
        ),
        (
            json!({"name":THREAD_UPDATED,"delivery":{"mode":"webhook","url":url}}),
            "delivery.secret is required",
        ),
        (
            params(THREAD_UPDATED, json!({}), url, "whsec_c2hvcnQ="),
            "24-64 bytes",
        ),
        (
            params(
                THREAD_UPDATED,
                json!({}),
                url,
                &format!("whsec_{}", STANDARD.encode([1u8; 65])),
            ),
            "24-64 bytes",
        ),
        (
            params(THREAD_UPDATED, json!({}), url, "plain-secret"),
            "whsec_",
        ),
    ];
    for (request, expected) in cases {
        let error = subscribe(&state, &grant, &request, &production)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{request}");
        assert!(
            error.message.contains(expected),
            "{request}: {}",
            error.message
        );
    }
    let mut bad_ttl = params(THREAD_UPDATED, json!({}), url, &secret());
    bad_ttl["ttlMs"] = json!("soon");
    assert!(
        subscribe(&state, &grant, &bad_ttl, &production)
            .await
            .unwrap_err()
            .message
            .contains("ttlMs")
    );
    // A callback that resolves to a private address fails the challenge before activation.
    for private in [
        "https://127.0.0.1/cb",
        "https://10.0.0.8/cb",
        "https://localhost/cb",
    ] {
        let error = subscribe(
            &state,
            &grant,
            &params(THREAD_UPDATED, json!({}), private, &secret()),
            &production,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode(CALLBACK_ENDPOINT_ERROR), "{private}");
        assert_eq!(
            error.data,
            Some(json!({"reason": "connection_refused"})),
            "{private}"
        );
        assert!(!error.message.contains("non-public"), "{}", error.message);
    }
    Ok(())
}

#[tokio::test]
async fn a_callback_that_does_not_echo_the_challenge_is_not_activated() -> anyhow::Result<()> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://localhost/unused")?;
    let state = state_for(pool).await?;
    let (url, _) = listen(false).await;
    let error = subscribe(
        &state,
        &some_grant(),
        &params(THREAD_UPDATED, json!({}), &url, &secret()),
        &Sender::loopback(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode(CALLBACK_ENDPOINT_ERROR));
    assert_eq!(error.data, Some(json!({"reason": "challenge_failed"})));
    assert_eq!(expiry(&json!({})).unwrap(), Some(DEFAULT_TTL_MS));
    assert_eq!(expiry(&json!({"ttlMs": null})).unwrap(), None);
    assert_eq!(expiry(&json!({"ttlMs": 1})).unwrap(), Some(MIN_TTL_MS));
    assert_eq!(
        expiry(&json!({"ttlMs": i64::MAX})).unwrap(),
        Some(DEFAULT_TTL_MS)
    );
    Ok(())
}

#[tokio::test]
async fn initialize_advertises_events_and_lists_them() -> anyhow::Result<()> {
    use tower::ServiceExt;
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let state = state_for(pool).await?;
    let app = Router::new()
        .route_service("/mcp", super::super::service(state))
        .route_layer(axum::middleware::from_fn(
            super::super::capabilities::rewrite_results,
        ));
    let request = |body: &str, version: Option<&str>| {
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if let Some(version) = version {
            request = request.header("mcp-protocol-version", version);
        }
        request
            .body(axum::body::Body::from(body.to_owned()))
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(request(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"c","version":"1"}}}"#, None))
        .await?;
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 20).await?)?;
    assert_eq!(
        body["result"]["capabilities"]["events"],
        json!({}),
        "{body}"
    );
    assert!(body["result"]["capabilities"]["tools"].is_object());
    // ChatGPT and Dots speak 2026-07-28: no initialize, discovery must still offer events.
    let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"dots","version":"1"}}"#;
    let mut discover = request(
        &format!(r#"{{"jsonrpc":"2.0","id":3,"method":"server/discover","params":{{{meta}}}}}"#),
        Some("2026-07-28"),
    );
    discover
        .headers_mut()
        .insert("mcp-method", "server/discover".parse()?);
    let response = app.clone().oneshot(discover).await?;
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 20).await?)?;
    assert!(
        body["result"]["supportedVersions"]
            .as_array()
            .is_some_and(|versions| versions.contains(&json!("2026-07-28"))),
        "{body}"
    );
    assert_eq!(
        body["result"]["capabilities"]["events"],
        json!({}),
        "{body}"
    );
    assert_eq!(
        body["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/ui"],
        json!({"mimeTypes": ["text/html;profile=mcp-app"]}),
        "{body}"
    );
    let response = app
        .oneshot(request(
            r#"{"jsonrpc":"2.0","id":2,"method":"events/list"}"#,
            Some("2025-06-18"),
        ))
        .await?;
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 20).await?)?;
    assert_eq!(body["result"], definitions(), "{body}");
    Ok(())
}

/// Org, project and agent connection for one member, as the delivery contract tests build them.
pub(crate) async fn member(state: &AppState, name: &str) -> anyhow::Result<Grant> {
    let pool = &state.pool;
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(actor)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.personal_org_in_tx(&mut tx, actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Events','events','tenant-events','project-events')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Events',$5,now()+interval '30 days')")
        .bind(grant.id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(grant)
}

/// A delivery thread with team work, and a `create discovery` ask invocation, both of `grant`.
pub(in crate::system_mcp) async fn work(
    pool: &PgPool,
    grant: &Grant,
) -> anyhow::Result<(Uuid, Uuid)> {
    let (thread, conversation, invocation) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4),($6,$2,$3,$3,'conversation',$4)")
        .bind(thread).bind(grant.org_id).bind(grant.project_id).bind(grant.actor_id).bind(conversation).bind(invocation).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Events','Contract')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6),($7,$2,NULL,$4,$5,'mcp-invocation-0123456789abcdef0123456789abcdef')")
        .bind(conversation).bind(grant.org_id).bind(thread).bind(grant.project_id).bind(grant.actor_id).bind(thread.to_string()).bind(invocation).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(grant.org_id).bind(grant.project_id).bind(conversation).bind(grant.actor_id).bind(grant.id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'fixture-session')")
        .bind(invocation).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((thread, invocation))
}

pub(super) async fn transcript(
    pool: &PgPool,
    conversation: Uuid,
    events: &[Value],
) -> anyhow::Result<()> {
    let next: i64 =
        sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1")
            .bind(conversation)
            .fetch_one(pool)
            .await?;
    for (offset, event) in events.iter().enumerate() {
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,$2,$3)")
            .bind(conversation).bind(next + offset as i64).bind(event).execute(pool).await?;
    }
    Ok(())
}

/// Wait for the callback to have received `count` events.
pub(super) async fn received(
    callback: &Callback,
    count: usize,
) -> Vec<(HeaderMap, Value, Vec<u8>)> {
    for _ in 0..100 {
        if callback.seen.lock().unwrap().len() >= count {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    callback.seen.lock().unwrap().clone()
}

pub(in crate::system_mcp) async fn sweep_and_settle(state: &AppState) -> anyhow::Result<()> {
    sweep::sweep(state, &Sender::loopback()).await?;
    // A webhook takes batches: its events wait until it has had none for `QUIET`.
    tokio::time::sleep(super::batch::QUIET + std::time::Duration::from_millis(300)).await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_events_reach_only_authorized_subscribers() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_events", exercise).await
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let sender = Sender::loopback();
    let owner = member(&state, "Owner").await?;
    let outsider = member(&state, "Outsider").await?;
    let (thread, invocation) = work(&pool, &owner).await?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // Reading an invocation resolves the configured agent connection; nothing is contacted.
    // SAFETY: database smokes run one at a time.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
        std::env::set_var(
            "STUDIO_BACKEND_CREDENTIALS_JSON",
            json!({"events":{"organizationId":owner.org_id,"tenantId":"tenant-events"}})
                .to_string(),
        );
    }
    let owner_state = scoped(&state, &owner);
    let outsider_state = scoped(&state, &outsider);

    // Subscribing activates only after the challenge, and is idempotent per identity.
    let (url, callback) = listen(true).await;
    let discovery = subscribe(
        &owner_state,
        &owner,
        &params(
            DISCOVERY_UPDATED,
            json!({"invocationId": invocation}),
            &url,
            &secret(),
        ),
        &sender,
    )
    .await?;
    let again = subscribe(
        &owner_state,
        &owner,
        &params(
            DISCOVERY_UPDATED,
            json!({"invocationId": invocation}),
            &url,
            &secret(),
        ),
        &sender,
    )
    .await?;
    assert_eq!(discovery["id"], again["id"]);
    assert!(discovery["refreshBefore"].is_string());
    assert_eq!(discovery["cursor"], Value::Null);
    let mut forever = params(THREAD_UPDATED, json!({}), &url, &secret());
    forever["ttlMs"] = Value::Null;
    let threads = subscribe(&owner_state, &owner, &forever, &sender).await?;
    assert_eq!(threads["refreshBefore"], Value::Null);

    // Another tenant's grant cannot name the owner's work, and sees none of it.
    for (event, arguments) in [
        (DISCOVERY_UPDATED, json!({"invocationId": invocation})),
        (THREAD_UPDATED, json!({"threadId": thread})),
    ] {
        let error = subscribe(
            &outsider_state,
            &outsider,
            &params(event, arguments, &url, &secret()),
            &sender,
        )
        .await
        .unwrap_err();
        assert!(
            error.message.contains("not one you can read"),
            "{}",
            error.message
        );
    }
    let (outsider_url, outsider_callback) = listen(true).await;
    subscribe(
        &outsider_state,
        &outsider,
        &params(THREAD_UPDATED, json!({}), &outsider_url, &secret()),
        &sender,
    )
    .await?;
    subscribe(
        &outsider_state,
        &outsider,
        &params(DISCOVERY_UPDATED, json!({}), &outsider_url, &secret()),
        &sender,
    )
    .await?;

    // discovery.updated: the stored transcript completes the ask.
    transcript(
        &pool,
        invocation,
        &[
            json!({"type":"message.received","data":{"message":"Question"}}),
            json!({"type":"message.completed","data":{"message":"The answer"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ],
    )
    .await?;
    sweep_and_settle(&state).await?;
    let seen = received(&callback, 1).await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    let (headers, body, raw) = &seen[0];
    assert_eq!(body["name"], DISCOVERY_UPDATED);
    assert_eq!(body["data"]["change"], "completed");
    assert_eq!(body["data"]["invocationId"], invocation.to_string());
    assert_eq!(body["data"]["result"], json!({"text":"The answer"}));
    assert_eq!(body["data"]["untrusted"], json!(["result", "summary"]));
    assert_eq!(
        body["data"]["summary"],
        "Chief answered your Discovery ask: “The answer.”"
    );
    assert_eq!(body["cursor"], Value::Null);
    assert_eq!(headers["webhook-id"], body["eventId"].as_str().unwrap());
    assert_eq!(
        headers[SUBSCRIPTION_HEADER],
        discovery["id"].as_str().unwrap()
    );
    let timestamp: i64 = headers["webhook-timestamp"].to_str()?.parse()?;
    assert_eq!(
        headers["webhook-signature"].to_str()?,
        Secret::parse(&secret())?.sign(body["eventId"].as_str().unwrap(), timestamp, raw)
    );
    // Nothing changed: a second sweep repeats nothing.
    sweep_and_settle(&state).await?;
    assert_eq!(received(&callback, 1).await.len(), 1);

    // thread.updated: the stored team-work state moves through real transitions.
    sqlx::query("UPDATE team_work SET state='running',progress='Working',updated_at=now() WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    sweep_and_settle(&state).await?;
    // A client's own subscription gets progress too, once the throttle gap has passed.
    sqlx::query("UPDATE mcp_event_observations SET observed_at=now()-interval '1 minute'")
        .execute(&pool)
        .await?;
    sqlx::query(
        "UPDATE team_work SET progress='Writing tests',updated_at=now() WHERE thread_id=$1",
    )
    .bind(thread)
    .execute(&pool)
    .await?;
    sweep_and_settle(&state).await?;
    let question = Uuid::new_v4();
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-1','Which database?',$3)")
        .bind(question).bind(thread).bind(owner.actor_id).execute(&pool).await?;
    sqlx::query("UPDATE team_work SET state='waiting',updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sweep_and_settle(&state).await?;
    let seen = received(&callback, 4).await;
    let changes: Vec<_> = seen[1..]
        .iter()
        .map(|(_, b, _)| (b["name"].clone(), b["data"]["change"].clone()))
        .collect();
    assert_eq!(
        changes,
        vec![
            (json!(THREAD_UPDATED), json!("started")),
            (json!(THREAD_UPDATED), json!("progress")),
            (json!(THREAD_UPDATED), json!("question")),
        ]
    );
    assert_eq!(seen[2].1["data"]["progress"], "Writing tests");
    let asked = &seen[3].1["data"];
    assert_eq!(asked["threadId"], thread.to_string());
    assert_eq!(
        asked["questions"],
        json!([{"id": question, "question": "Which database?", "respondentId": owner.actor_id, "waitForAnswer": true}])
    );
    assert_eq!(
        seen[1].0[SUBSCRIPTION_HEADER],
        threads["id"].as_str().unwrap()
    );
    assert!(
        outsider_callback.seen.lock().unwrap().is_empty(),
        "no cross-tenant events"
    );

    // 410 ends the subscription; 413 drops only the event.
    callback.statuses.lock().unwrap().push(413);
    sqlx::query("UPDATE team_work SET state='ready',updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sweep_and_settle(&state).await?;
    assert_eq!(received(&callback, 5).await.len(), 5);
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1")
            .bind(owner.id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(live, 2);
    callback.statuses.lock().unwrap().push(410);
    sqlx::query("UPDATE team_work SET state='completed',updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    sweep_and_settle(&state).await?;
    let seen = received(&callback, 6).await;
    assert_eq!(seen[5].1["data"]["change"], "completed");
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT id FROM mcp_event_subscriptions WHERE grant_id=$1")
            .bind(owner.id)
            .fetch_all(&pool)
            .await?;
    assert_eq!(
        remaining,
        vec![discovery["id"].as_str().unwrap().to_owned()]
    );

    // Unsubscribing names the same subscription; revoking the connection ends the rest.
    unsubscribe(&owner_state, &owner, &json!({"name": DISCOVERY_UPDATED, "arguments": {"invocationId": invocation}, "delivery": {"url": url}})).await?;
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1")
            .bind(owner.id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(live, 0);
    sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
        .bind(outsider.id)
        .execute(&pool)
        .await?;
    sweep_and_settle(&state).await?;
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_event_subscriptions")
        .fetch_one(&pool)
        .await?;
    assert_eq!(live, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_only_signals_auto_start_is_quiet() -> anyhow::Result<()> {
    studio_db::test_util::isolated("quiet_signals_start", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let (automatic, invocation) = work(&pool, &owner).await?;
        sqlx::query("UPDATE agent_conversations SET creation_operation='first' WHERE id=$1")
            .bind(invocation)
            .execute(&pool)
            .await?;
        let (manual, _) = work(&pool, &owner).await?;
        let job = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO signals_discovery_jobs
              (id,org_id,project_id,source_key,kind,incident_id,title,reference,thread_id)
             VALUES($1,$2,$3,'automatic','incident',$5,'Investigation','{}',$4)",
        )
        .bind(job)
        .bind(owner.org_id)
        .bind(owner.project_id)
        .bind(automatic)
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await?;
        let (url, callback) = listen(true).await;
        subscribe(
            &scoped(&state, &owner),
            &owner,
            &params(THREAD_UPDATED, json!({}), &url, &secret()),
            &Sender::loopback(),
        )
        .await?;
        let (watch_url, watcher) = listen(true).await;
        subscribe(
            &scoped(&state, &owner),
            &owner,
            &params(
                THREAD_UPDATED,
                json!({"threadId":automatic}),
                &watch_url,
                &secret(),
            ),
            &Sender::loopback(),
        )
        .await?;

        sqlx::query(
            "UPDATE team_work SET state='running',updated_at=now(),
             start_operation=CASE WHEN thread_id=$1 THEN $3 ELSE start_operation END
             WHERE thread_id IN ($1,$2)",
        )
        .bind(automatic)
        .bind(manual)
        .bind(format!("signals-incident:{job}"))
        .execute(&pool)
        .await?;
        sweep_and_settle(&state).await?;
        let seen = received(&callback, 1).await;
        let starts: Vec<_> = seen
            .iter()
            .filter(|(_, event, _)| event["data"]["change"] == "started")
            .map(|(_, event, _)| &event["data"]["threadId"])
            .collect();
        assert_eq!(starts, [&json!(manual)]);
        let watched_start = nth(&watcher, 0)
            .await
            .map(|(_, event)| event["change"].clone());

        step(
            &state,
            automatic,
            "UPDATE team_work SET state='blocked',updated_at=now() WHERE thread_id=$1",
        )
        .await?;
        let delivery = Uuid::new_v4();
        let mut retry = pool.begin().await?;
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'Retry')")
            .bind(delivery)
            .bind(automatic)
            .execute(&mut *retry)
            .await?;
        sqlx::query(
            "INSERT INTO team_delivery_retries
             (thread_id,actor_id,operation_id,delivery_id,grant_id)
             VALUES($1,$2,'manual-retry',$3,$4)",
        )
        .bind(automatic)
        .bind(owner.actor_id)
        .bind(delivery)
        .bind(owner.id)
        .execute(&mut *retry)
        .await?;
        sqlx::query("UPDATE team_work SET state='queued',updated_at=now() WHERE thread_id=$1")
            .bind(automatic)
            .execute(&mut *retry)
            .await?;
        retry.commit().await?;
        step(
            &state,
            automatic,
            "UPDATE team_work SET state='running',updated_at=now() WHERE thread_id=$1",
        )
        .await?;
        let retry_start = nth(&callback, seen.len() + 1)
            .await
            .map(|(_, event)| (event["change"].clone(), event["threadId"].clone()));
        assert_eq!(
            (watched_start, retry_start),
            (
                Some(json!("started")),
                Some((json!("started"), json!(automatic)))
            ),
            "the explicit watch sees the automatic start; the broad watch sees the manual retry"
        );

        step(
            &state,
            automatic,
            "UPDATE team_work SET state='completed',updated_at=now() WHERE thread_id=$1",
        )
        .await?;
        let (_, completed) = nth(&callback, seen.len() + 2)
            .await
            .expect("completion still arrives");
        assert_eq!(completed["change"], "completed");
        assert_eq!(completed["threadId"], json!(automatic));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_studio_webhooks_report_progress_and_route_questions() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_studio_webhooks", studio_webhook).await
}

async fn studio_webhook(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let teammate = member(&state, "Teammate").await?;
    let (thread, _) = work(&pool, &owner).await?;
    // A receiver that cannot echo a challenge, as a Grok routine webhook.
    let (url, callback) = listen(false).await;
    let webhook = |events: &[&str]| settings::Webhook {
        url: Some(url.clone()),
        authorization: Some("Bearer routine-token".into()),
        clear_authorization: false,
        label: None,
        events: events.iter().map(|e| (*e).to_owned()).collect(),
        batch: None,
    };
    // Without a way to hear events, help offers one to the person.
    let help = settings::help(&state, &owner).await?;
    assert!(help["suggestion"]["ask"].as_str().is_some(), "{help}");
    // Every place that sends the person to Settings > Agents gives the absolute link.
    let agents = "http://localhost/#settings/agents";
    assert!(
        help["suggestion"]["ifYouCannotCreateIt"]
            .as_str()
            .unwrap_or_default()
            .contains(agents),
        "{help}"
    );
    assert!(
        help["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|step| step.as_str().unwrap_or_default().contains(agents)),
        "{help}"
    );
    // The routine names which decision is waiting, who proposed it and what it asks, and
    // offers the decision in the chat.
    // Another client's webhook choice gives the routine its instructions.
    let webhook_choice = help["suggestion"]["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|choice| choice["id"] == "webhook")
        .expect("a webhook choice");
    let routine = webhook_choice["steps"][1].as_str().unwrap_or_default();
    for told in [
        "Tell the person data.summary. It is the message",
        "When data has decideWith, ask the person to accept or reject and why",
    ] {
        assert!(routine.contains(told), "{told}: {help}");
    }
    // Grok Bot registers as Cursor with Cursor's web and loopback callbacks: Cursor's help, as
    // before the host lookup. A registration that is gone reads as other, not its raw id.
    let mut grok_bot = owner.clone();
    grok_bot.client_id = format!("dcr_{}", "g".repeat(43));
    sqlx::query("INSERT INTO agent_oauth_registrations(client_id,name,redirect_uris,expires_at) VALUES($1,'Cursor',$2,now()+interval '1 day')")
        .bind(&grok_bot.client_id)
        .bind(vec![
            "http://localhost:8787/callback",
            crate::agent_access::CURSOR_WEB_REDIRECT_URI,
        ])
        .execute(&pool)
        .await?;
    assert_eq!(settings::help(&state, &grok_bot).await?["client"], "cursor");
    let mut gone = owner.clone();
    gone.client_id = format!("dcr_{}", "z".repeat(43));
    assert_eq!(settings::help(&state, &gone).await?["client"], "other");
    settings::configure(
        &state,
        &owner,
        webhook(&[THREAD_UPDATED]),
        &Sender::loopback(),
    )
    .await?;
    // Saving again replaces, never duplicates.
    settings::configure(
        &state,
        &owner,
        webhook(&[THREAD_UPDATED]),
        &Sender::loopback(),
    )
    .await?;
    let seen = received(&callback, 2).await;
    assert_eq!(seen[0].1["name"], "webhook.test");
    assert_eq!(seen[0].0["authorization"], "Bearer routine-token");
    // Teammates' messages and followed threads' activity always ride along with the chosen events.
    let held = store::held(&pool, owner.id).await?;
    let events: Vec<&str> = held.iter().map(|h| h.0.as_str()).collect();
    assert_eq!(
        events,
        [MESSAGE_UPDATED, THREAD_ACTIVITY, THREAD_UPDATED],
        "{held:?}"
    );
    assert!(held.iter().all(|h| h.1 == "studio"), "{held:?}");

    step(&state, thread, "UPDATE team_work SET state='running',progress='Reading the code',updated_at=now() WHERE thread_id=$1").await?;
    let (headers, started) = nth(&callback, 2).await.expect("started");
    assert_eq!(started["change"], "started");
    assert_eq!(headers["authorization"], "Bearer routine-token");
    assert_eq!(
        started["studioUrl"],
        format!("http://localhost/threads/{thread}")
    );
    assert_eq!(
        started["readWith"],
        json!({"tool":"read","arguments":{"path":format!("threads/{thread}")}})
    );
    assert!(started.get("next").is_none(), "{started}");
    // New progress inside the gap is held, then reported once the gap has passed.
    step(
        &state,
        thread,
        "UPDATE team_work SET progress='Writing tests',updated_at=now() WHERE thread_id=$1",
    )
    .await?;
    assert!(nth(&callback, 3).await.is_none(), "progress is throttled");
    sqlx::query("UPDATE mcp_event_observations SET observed_at=now()-interval '1 minute'")
        .execute(&pool)
        .await?;
    step(
        &state,
        thread,
        "UPDATE team_work SET progress='Running tests',updated_at=now() WHERE thread_id=$1",
    )
    .await?;
    let (_, progress) = nth(&callback, 3).await.expect("progress");
    assert_eq!(progress["change"], "progress");
    assert_eq!(progress["progress"], "Running tests");
    assert_eq!(
        progress["summary"],
        format!(
            "“Events” reported progress: “Running tests.” Open in Hamster: http://localhost/threads/{thread}"
        )
    );

    // A teammate's question is news; the owner's own question carries the answering call.
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-1','Which API?',$3)")
        .bind(Uuid::new_v4()).bind(thread).bind(teammate.actor_id).execute(&pool).await?;
    step(
        &state,
        thread,
        "UPDATE team_work SET state='waiting',updated_at=now() WHERE thread_id=$1",
    )
    .await?;
    let (_, theirs) = nth(&callback, 4).await.expect("teammate question");
    assert_eq!(theirs["change"], "question");
    assert_eq!(
        theirs["summary"],
        format!(
            "“Events” asked a teammate: “Which API?” Open in Hamster: http://localhost/threads/{thread}"
        )
    );
    let mine = Uuid::new_v4();
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-2','Which database?',$3)")
        .bind(mine).bind(thread).bind(owner.actor_id).execute(&pool).await?;
    step(
        &state,
        thread,
        "UPDATE team_work SET updated_at=now() WHERE thread_id=$1",
    )
    .await?;
    let (_, asked) = nth(&callback, 5).await.expect("owner question");
    assert_eq!(
        asked["answerWith"],
        json!({"tool":"update","arguments":{"path":format!("threads/{thread}/questions/{mine}?key=<key>")}})
    );
    assert!(theirs.get("answerWith").is_none(), "{theirs}");

    // Settings shows whether the receiver accepts events: delivered so far, then a 401.
    let view = store::studio(&pool, owner.id).await?.expect("webhook");
    assert!(view.last_delivery_at.is_some() && view.last_delivery_error.is_none());
    let before_401 = callback.seen.lock().unwrap().len();
    callback.statuses.lock().unwrap().push(401);
    step(
        &state,
        thread,
        "UPDATE team_work SET state='completed',updated_at=now() WHERE thread_id=$1",
    )
    .await?;
    let seen = received(&callback, before_401 + 1).await;
    // Permanent 4xx fails on the first attempt without retries; wait for the recorded outcome.
    let mut view = store::studio(&pool, owner.id).await?.expect("webhook");
    for _ in 0..60 {
        if view.last_delivery_error.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        view = store::studio(&pool, owner.id).await?.expect("webhook");
    }
    assert_eq!(seen.len(), before_401 + 1, "401 is not retried");
    assert_eq!(
        callback.seen.lock().unwrap().len(),
        before_401 + 1,
        "401 is not retried"
    );
    assert_eq!(
        view.last_delivery_error.as_deref(),
        Some("Not delivered. The webhook answered with a client error status.")
    );
    // A thread-only failure does not yet establish that message delivery failed.
    let thread_only_help = settings::help(&state, &owner).await?;
    assert_eq!(
        thread_only_help["messageDelivery"],
        json!({"connection": "receiving", "member": "receiving"}),
        "{thread_only_help}"
    );
    assert!(
        thread_only_help.get("suggestion").is_none(),
        "a healthy message subscription ends the offer: {thread_only_help}"
    );
    // Record the same outcome for the message subscription before checking its repair offer.
    sqlx::query(
        "UPDATE mcp_event_subscriptions SET last_delivery_error=$3 WHERE grant_id=$1 AND event=$2",
    )
    .bind(owner.id)
    .bind(MESSAGE_UPDATED)
    .bind(&view.last_delivery_error)
    .execute(&pool)
    .await?;
    let help = settings::help(&state, &owner).await?;
    assert_eq!(help["webhooks"][0]["setIn"], "studio");
    assert_eq!(help["webhooks"][0]["host"], "127.0.0.1");
    assert_eq!(
        help["messageDelivery"],
        json!({"connection": "failing", "member": "failing"}),
        "{help}"
    );
    assert_eq!(
        help["suggestion"]["ask"],
        "Hamster has a last delivery error for this connection. Teammates' messages may wait until you next use this bot. Do you want me to help repair message delivery?",
        "a failing webhook must offer repair: {help}"
    );

    // The connection's own agent sets the same webhook through the MCP.
    let (other_url, other) = listen(false).await;
    let saved = mcp(
        &state,
        &owner,
        "webhook.save",
        json!({"url": other_url, "authorization": "Bearer agent-made"}),
    )
    .await?;
    assert_eq!(saved["webhook"]["host"], "127.0.0.1");
    assert_eq!(saved["webhook"]["authorization"], true);
    let events = saved["webhook"]["events"].as_array().unwrap().len();
    assert_eq!(events, 5, "every kind by default: {saved}");
    assert_eq!(
        saved["webhook"]["batch"], true,
        "batches by default: {saved}"
    );
    let seen = received(&other, 1).await;
    assert_eq!(seen[0].0["authorization"], "Bearer agent-made");
    let read = mcp(&state, &owner, "webhook.get", json!({})).await?;
    assert_eq!(read["webhook"], saved["webhook"]);
    // A receiver that refuses the test event keeps the earlier webhook.
    let (refusing, refuser) = listen(false).await;
    refuser.statuses.lock().unwrap().push(401);
    let refused = mcp(&state, &owner, "webhook.save", json!({"url": refusing})).await;
    assert!(refused.is_err());
    assert_eq!(store::held(&pool, owner.id).await?.len(), 5);
    mcp(&state, &owner, "webhook.remove", json!({})).await?;
    assert!(store::held(&pool, owner.id).await?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_studio_message_webhook_retest_repairs_without_duplication() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("studio_message_repair", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Studio repair").await?;
        let setup = settings::help(&state, &owner).await?;
        let expected_setup = serde_json::to_vec(&setup["suggestion"])?;
        let (url, callback) = listen(false).await;
        let input = json!({"url":url,"authorization":"Bearer existing-key","events":[MESSAGE_UPDATED]});
        mcp(&state, &owner, "webhook.save", input.clone()).await?;
        sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_error='private receiver error' WHERE grant_id=$1")
            .bind(owner.id).execute(&pool).await?;
        let failing = settings::help(&state, &owner).await?;
        assert_repair_procedure(&failing, "repair_webhook");
        let before = store::held(&pool, owner.id).await?;
        let read = mcp(&state, &owner, "webhook.get", json!({})).await?;
        assert!(read["webhook"].is_object(), "{read}");
        mcp(&state, &owner, "webhook.save", input).await?;
        let seen = received(&callback, 2).await;
        assert_eq!(seen[1].1["name"], "webhook.test");
        let (sub_id, stored_secret, sealed_secret): (String, String, Option<String>) =
            sqlx::query_as("SELECT id,secret,secret_sealed FROM mcp_event_subscriptions WHERE grant_id=$1 AND event=$2")
                .bind(owner.id)
                .bind(MESSAGE_UPDATED)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            stored_secret,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL
        );
        let signing_secret = studio_core::column_seal::open_required_sealed(
            None,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
            &sub_id,
            &owner.id.to_string(),
            stored_secret,
            sealed_secret,
        )?;
        let timestamp: i64 = seen[1].0["webhook-timestamp"].to_str()?.parse()?;
        assert_eq!(
            seen[1].0["webhook-signature"].to_str()?,
            Secret::parse(&signing_secret)?.sign(seen[1].1["eventId"].as_str().unwrap(), timestamp, &seen[1].2)
        );
        assert_eq!(seen[1].0["authorization"], "Bearer existing-key");
        assert_eq!(store::held(&pool, owner.id).await?, before);
        let repaired = settings::help(&state, &owner).await?;
        assert_eq!(repaired["messageDelivery"]["connection"], "receiving");
        assert!(repaired.get("suggestion").is_none(), "{repaired}");
        mcp(&state, &owner, "webhook.remove", json!({})).await?;
        let none = settings::help(&state, &owner).await?;
        assert_eq!(none["messageDelivery"]["connection"], "none");
        assert_eq!(serde_json::to_vec(&none["suggestion"])?, expected_setup);
        assert_eq!(none["steps"], setup["steps"]);
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_client_message_subscription_rechallenge_repairs_without_duplication()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("client_message_repair", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Client repair").await?;
        let (url, callback) = listen(true).await;
        let input = params(MESSAGE_UPDATED, json!({}), &url, &secret());
        let initial = subscribe(&state, &owner, &input, &Sender::loopback()).await?;
        let before = store::held(&pool, owner.id).await?;
        sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_error='private callback error' WHERE grant_id=$1")
            .bind(owner.id).execute(&pool).await?;
        assert!(store::verification(&pool, owner.id, &url).await?.is_some());
        let failing = settings::help(&state, &owner).await?;
        assert_repair_procedure(&failing, "repair_message_subscription");
        let refreshed = subscribe(&state, &owner, &input, &Sender::loopback()).await?;
        assert_eq!(refreshed["id"], initial["id"]);
        assert_eq!(callback.challenges.load(std::sync::atomic::Ordering::SeqCst), 2);
        {
            let verifications = callback.verifications.lock().unwrap();
            assert_eq!(verifications.len(), 2);
            let (headers, body, raw) = &verifications[1];
            assert_eq!(body["type"], "verification");
            assert_ne!(body["challenge"], verifications[0].1["challenge"]);
            assert_eq!(headers[SUBSCRIPTION_HEADER].to_str()?, initial["id"].as_str().unwrap());
            let timestamp: i64 = headers["webhook-timestamp"].to_str()?.parse()?;
            assert_eq!(
                headers["webhook-signature"].to_str()?,
                Secret::parse(&secret())?.sign(headers["webhook-id"].to_str()?, timestamp, raw)
            );
        }
        assert_eq!(store::held(&pool, owner.id).await?, before);
        let repaired = settings::help(&state, &owner).await?;
        assert_eq!(repaired["messageDelivery"]["connection"], "receiving");
        assert!(repaired.get("suggestion").is_none(), "{repaired}");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_message_repair_ignores_unrelated_transport_ownership() -> anyhow::Result<()> {
    studio_db::test_util::isolated("message_repair_owner", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Mixed repair").await?;
        let insert = "INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at,last_delivery_error) VALUES($1,$2,$3,'{}',$4,$5,$6,now()+interval '1 day','private delivery error')";
        for (id, event, origin) in [
            ("sub_00000000000000000000000000000001", THREAD_UPDATED, "client"),
            ("sub_00000000000000000000000000000002", MESSAGE_UPDATED, "studio"),
        ] {
            sqlx::query(insert).bind(id).bind(owner.id).bind(event)
                .bind(format!("https://{origin}.example/callback")).bind(secret()).bind(origin)
                .execute(&pool).await?;
        }
        assert_repair_procedure(&settings::help(&state, &owner).await?, "repair_webhook");
        sqlx::query(insert).bind("sub_00000000000000000000000000000003").bind(owner.id)
            .bind(MESSAGE_UPDATED).bind("https://client.example/messages").bind(secret()).bind("client")
            .execute(&pool).await?;
        assert_repair_procedure(&settings::help(&state, &owner).await?, "repair_message_subscription");
        sqlx::query("DELETE FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio'")
            .bind(owner.id).execute(&pool).await?;
        sqlx::query(insert).bind("sub_00000000000000000000000000000004").bind(owner.id)
            .bind(THREAD_UPDATED).bind("https://studio.example/threads").bind(secret()).bind("studio")
            .execute(&pool).await?;
        assert_repair_procedure(&settings::help(&state, &owner).await?, "repair_message_subscription");
        Ok(())
    }).await
}

fn assert_repair_procedure(help: &Value, action: &str) {
    let offer = &help["suggestion"];
    assert_eq!(offer["action"], action, "{help}");
    assert_eq!(help["steps"], offer["onYes"], "{help}");
    assert!(offer.get("ifYouCannotCreateIt").is_none(), "{help}");
    let steps: Vec<_> = offer["onYes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step.as_str().unwrap())
        .collect();
    assert_eq!(steps.len(), 4, "{help}");
    let procedure = steps.join(" ");
    assert!(!procedure.contains("Create a "), "{help}");
    assert!(!procedure.contains("RemoteTrigger"), "{help}");
    assert!(!procedure.contains("private delivery error"), "{help}");
    assert!(!procedure.contains(".example"), "{help}");
    if action == "repair_webhook" {
        assert!(steps[0].starts_with("Read webhook"), "{help}");
        assert!(steps[1].contains("Call update webhook"), "{help}");
        assert!(
            steps[2].contains("signed test succeeds") && steps[2].contains("stop"),
            "{help}"
        );
        assert!(steps[3].contains("consent before replacing"), "{help}");
        assert!(!procedure.contains("events/subscribe"), "{help}");
    } else {
        assert!(steps[1].contains("events/subscribe"), "{help}");
        assert!(
            steps[1].contains("same message.updated subscription"),
            "{help}"
        );
        assert!(!procedure.contains("read webhook"), "{help}");
        assert!(!procedure.contains("update webhook"), "{help}");
        assert!(
            steps[2].contains("refresh succeeds") && steps[2].contains("stop"),
            "{help}"
        );
        assert!(steps[3].contains("next time they use this bot"), "{help}");
    }
}

/// One `webhook` call as the connection's agent makes it.
async fn mcp(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: Value,
) -> crate::error::AppResult<Value> {
    settings::execute_with(state, grant, operation, &args, &Sender::loopback()).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_webhook_deletion_requires_the_connections_owner() -> anyhow::Result<()> {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    studio_db::test_util::isolated("mcp_webhook_owner", |pool| async move {
        let mut state = state_for(pool.clone()).await?;
        let mut configuration = config();
        configuration.smoke_token = Some("webhook-owner-fixture".into());
        state.config = Arc::new(configuration);
        let owner = member(&state, "Webhook owner").await?;
        let other = member(&state, "Other connection owner").await?;
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2")
            .bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        state.authz.check(owner.actor_id, owner.org_id, owner.project_id, "read").await?;
        assert!(matches!(
            state.authz.check(owner.actor_id, owner.org_id, owner.org_id, "manage_org").await,
            Err(crate::error::AppError::Forbidden)
        ));
        let mut cookies = Vec::new();
        for actor in [owner.actor_id, other.actor_id] {
            let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
                [Uuid::new_v4().into_bytes(), Uuid::new_v4().into_bytes()].concat(),
            );
            sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'webhook-csrf','smoke',now()+interval '1 hour')")
                .bind(Uuid::new_v4()).bind(actor).bind(hex::encode(Sha256::digest(token.as_bytes())))
                .execute(&pool).await?;
            cookies.push(format!("studio-session-{}={token}", &hex::encode(Sha256::digest(state.config.public_origin.as_bytes()))[..12]));
        }
        let (url, _) = listen(false).await;
        for grant in [&owner, &other] {
            mcp(&state, grant, "webhook.save", json!({"url":url})).await?;
        }
        let snapshot = "SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM mcp_event_subscriptions t";
        let other_before = store::held(&pool, other.id).await?;
        let app = settings::router().with_state(state.clone());
        for (case, cookie, active, expected) in [
            ("another owner", &cookies[1], true, StatusCode::NOT_FOUND),
            ("inactive owner", &cookies[0], false, StatusCode::NOT_FOUND),
            ("active viewer owner", &cookies[0], true, StatusCode::NO_CONTENT),
        ] {
            sqlx::query("UPDATE memberships SET active=$3 WHERE org_id=$1 AND user_id=$2")
                .bind(owner.org_id).bind(owner.actor_id).bind(active).execute(&pool).await?;
            let before: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
            let response = app.clone().oneshot(Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/agent-connections/{}/webhook", owner.id))
                .header("cookie", cookie)
                .header("origin", "http://localhost")
                .header("x-studio-csrf", "webhook-csrf")
                .body(Body::empty())?).await?;
            assert_eq!(response.status(), expected, "{case}");
            if expected != StatusCode::NO_CONTENT {
                let after: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
                assert_eq!(after, before, "{case}: refused delete changed subscriptions");
            } else {
                assert!(store::held(&pool, owner.id).await?.is_empty());
            }
            assert_eq!(store::held(&pool, other.id).await?, other_before, "{case}: another connection changed");
        }
        Ok(())
    }).await
}

/// `notifications` saves and reads this connection's profile with or without a webhook.
/// A missing row is all, a bad value is refused with the level lines, and another member's
/// connection stays as it was.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_notifications_profile_is_this_connection_only() -> anyhow::Result<()> {
    studio_db::test_util::isolated("notifications_profile", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Profile owner").await?;
        let other = member(&state, "Other profile").await?;
        let unread = mcp(&state, &owner, "notifications.get", json!({})).await?;
        assert_eq!(unread["profile"], "all", "{unread}");
        assert_eq!(
            unread["levels"],
            json!(super::updates::connection_levels()),
            "{unread}"
        );
        let webhook = mcp(&state, &owner, "webhook.get", json!({})).await?;
        assert!(webhook["webhook"].is_null(), "{webhook}");
        assert_eq!(webhook["profile"], "all", "{webhook}");
        let (url, _) = listen(false).await;
        let saved_hook = mcp(&state, &owner, "webhook.save", json!({"url": url})).await?;
        assert_eq!(
            saved_hook["profile"], "all",
            "left out keeps no row as All: {saved_hook}"
        );
        let saved = mcp(
            &state,
            &owner,
            "notifications.save",
            json!({"profile": "none"}),
        )
        .await?;
        assert_eq!(saved["profile"], "none", "{saved}");
        assert_eq!(saved["levels"], unread["levels"], "{saved}");
        let read = mcp(&state, &owner, "notifications.get", json!({})).await?;
        assert_eq!(read["profile"], "none", "{read}");
        let kept = mcp(&state, &owner, "webhook.get", json!({})).await?;
        assert!(kept["webhook"].is_object(), "the webhook stays: {kept}");
        let refused = mcp(
            &state,
            &owner,
            "notifications.save",
            json!({"profile": "loud"}),
        )
        .await;
        assert_eq!(
            refused.unwrap_err().to_string(),
            super::updates::refuse_profile("loud")
        );
        let still = mcp(&state, &owner, "notifications.get", json!({})).await?;
        assert_eq!(still["profile"], "none", "{still}");
        let other_saved = mcp(
            &state,
            &other,
            "notifications.save",
            json!({"profile": "balanced"}),
        )
        .await?;
        assert_eq!(other_saved["profile"], "balanced", "{other_saved}");
        let owner_after = mcp(&state, &owner, "notifications.get", json!({})).await?;
        assert_eq!(
            owner_after["profile"], "none",
            "another member's connection is unchanged: {owner_after}"
        );
        let with_level = mcp(
            &state,
            &owner,
            "webhook.save",
            json!({"url": url, "profile": "balanced"}),
        )
        .await?;
        assert_eq!(with_level["profile"], "balanced", "{with_level}");
        let read_back = mcp(&state, &owner, "notifications.get", json!({})).await?;
        assert_eq!(read_back["profile"], "balanced", "{read_back}");
        assert_eq!(read_back["levels"], unread["levels"], "{read_back}");
        let shown = mcp(&state, &owner, "webhook.get", json!({})).await?;
        assert_eq!(shown["profile"], "balanced", "{shown}");
        mcp(&state, &owner, "webhook.save", json!({"url": url})).await?;
        let kept_level = mcp(&state, &owner, "notifications.get", json!({})).await?;
        assert_eq!(
            kept_level["profile"], "balanced",
            "left out keeps the saved profile: {kept_level}"
        );
        let bad_hook = mcp(
            &state,
            &owner,
            "webhook.save",
            json!({"url": url, "profile": "loud"}),
        )
        .await;
        assert_eq!(
            bad_hook.unwrap_err().to_string(),
            super::updates::refuse_profile("loud")
        );
        let still_balanced = mcp(&state, &owner, "notifications.get", json!({})).await?;
        assert_eq!(still_balanced["profile"], "balanced", "{still_balanced}");
        Ok(())
    })
    .await
}

/// Only the hand-off member's connections in its organization get the notice.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_handoff_notice_stays_in_its_organization() -> anyhow::Result<()> {
    studio_db::test_util::isolated("handoff_notice_org", |pool| async move {
        let _webhooks = crate::integrations::conversations::fake_harness::Environment::keys(&[
            "STUDIO_DEV_WEBHOOKS",
        ]);
        // SAFETY: database tests run one at a time.
        unsafe { std::env::set_var("STUDIO_DEV_WEBHOOKS", "loopback") };
        let state = state_for(pool.clone()).await?;
        let (handoff, teammate) = decider_and_editor(&state).await?;
        let elsewhere = member(&state, "Another organization").await?;
        let other_connection = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Elsewhere',$5,now()+interval '1 hour')")
            .bind(other_connection).bind(handoff.actor_id).bind(elsewhere.org_id).bind(elsewhere.project_id)
            .bind(Uuid::new_v4().to_string()).execute(&pool).await?;
        let (inside, heard) = listen(false).await;
        let (outside, overheard) = listen(false).await;
        let (teammate_url, teammate_callback) = listen(false).await;
        for (id, grant, url) in [
            ("sub_00000000000000000000000000000001", handoff.id, &inside),
            ("sub_00000000000000000000000000000002", other_connection, &outside),
            ("sub_00000000000000000000000000000003", teammate.id, &teammate_url),
        ] {
            sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at) VALUES($1,$2,$3,'{}',$4,$5,'studio',now()+interval '1 day')")
                .bind(id).bind(grant).bind(SETUP_UPDATED).bind(url).bind(secret()).execute(&pool).await?;
        }
        studio_core::column_seal::backfill(&pool, None).await?;
        crate::system_mcp::setup::notify_signals_handoff(&state, handoff.actor_id, handoff.org_id, "No work started.").await;
        let seen = received(&heard, 1).await;
        assert_eq!(seen.len(), 1, "{seen:?}");
        let data = &seen[0].1["data"];
        assert_eq!(data["step"], crate::system_mcp::setup::SIGNALS_HANDOFF, "{data}");
        assert_eq!(data["summary"], "No work started.", "{data}");
        assert!(overheard.seen.lock().unwrap().is_empty(), "another organization heard the notice");
        assert!(teammate_callback.seen.lock().unwrap().is_empty(), "a teammate heard the notice");
        Ok(())
    }).await
}

async fn step(state: &AppState, thread: Uuid, sql: &str) -> anyhow::Result<()> {
    sqlx::query(sql).bind(thread).execute(&state.pool).await?;
    sweep_and_settle(state).await
}

/// The `index`th event the callback received, if it arrives.
async fn nth(callback: &Callback, index: usize) -> Option<(HeaderMap, Value)> {
    let seen = received(callback, index + 1).await;
    seen.get(index)
        .map(|(headers, body, _)| (headers.clone(), body["data"].clone()))
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops an isolated schema"]
async fn postgres_decisions_reach_only_members_who_decide() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_decisions", decisions).await
}

/// Grant `user` one of the narrow custom test roles (`Editor`, `Reviewer`, ...) on `resource`,
/// as an admin could with a custom role. The organization's tiers are too broad for tests
/// whose point is one action boundary.
pub(in crate::system_mcp) async fn grant_test_role(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    resource: Uuid,
    user: Uuid,
    role: &str,
) -> anyhow::Result<()> {
    crate::authz::test_roles::seed_test_roles(conn, org).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5")
        .bind(Uuid::new_v4()).bind(org).bind(resource).bind(user).bind(role)
        .execute(&mut *conn).await?;
    Ok(())
}

/// A project whose owner may decide (Admin of the org) on ChatGPT, and an invited
/// Editor who may not, each with an agent connection.
pub(crate) async fn decider_and_editor(state: &AppState) -> anyhow::Result<(Grant, Grant)> {
    let (owner, editor) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = state.pool.begin().await?;
    for (user, name) in [(owner, "Decider"), (editor, "Editor")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(editor)
        .execute(&mut *tx)
        .await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Decisions','decisions')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    grant_test_role(&mut tx, org, project, editor, "Editor").await?;
    let mut grants = Vec::new();
    for (user, client) in [(owner, "openai"), (editor, "other")] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,'Decisions',$6,now()+interval '30 days')")
            .bind(id).bind(user).bind(org).bind(project).bind(client).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        grants.push(Grant {
            id,
            actor_id: user,
            org_id: org,
            project_id: project,
            client_id: client.into(),
        });
    }
    tx.commit().await?;
    let editor = grants.pop().expect("editor");
    Ok((grants.pop().expect("decider"), editor))
}

/// A member of the decider's organization invited to its project as Reviewer (read and
/// approve), with an agent connection.
pub(crate) async fn reviewer(state: &AppState, decider: &Grant) -> anyhow::Result<Grant> {
    let user = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Reviewer')")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(decider.org_id)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    grant_test_role(
        &mut tx,
        decider.org_id,
        decider.project_id,
        user,
        "Reviewer",
    )
    .await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: user,
        org_id: decider.org_id,
        project_id: decider.project_id,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Decisions',$5,now()+interval '30 days')")
        .bind(grant.id).bind(user).bind(grant.org_id).bind(grant.project_id).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(grant)
}

/// Link a document under a private thread only the owner holds, so project participants
/// lose read on it (as `lifecycle_smoke`'s linked-document case does).
async fn hide(state: &AppState, owner: &Grant, document: Uuid) -> anyhow::Result<()> {
    let thread = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
        .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
        .bind(document).bind(owner.org_id).bind(owner.project_id).bind(thread).bind(owner.actor_id)
        .bind(json!({"format":"okf","fileId":document,"projectId":owner.project_id})).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, owner.org_id, thread, owner.actor_id)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// One knowledge call as the grant's agent makes it.
pub(crate) async fn knowledge(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: Value,
) -> crate::error::AppResult<Value> {
    external_agents::execute(&scoped(state, grant), grant, operation, &args).await
}

/// An agent's new proposal (`create knowledge/decisions/<slug>.md`): its document ID.
pub(crate) async fn propose(
    state: &AppState,
    grant: &Grant,
    slug: &str,
    title: &str,
) -> anyhow::Result<Uuid> {
    let content = format!(
        "---\ntype: Decision\ntitle: {title:?}\nsupabuild:\n  status: proposed\n---\n{title}.\n"
    );
    let created = knowledge(
        state,
        grant,
        "knowledge.create",
        json!({"operationId": format!("propose-{slug}"), "path": format!("decisions/{slug}.md"), "content": content}),
    )
    .await?;
    Ok(serde_json::from_value(created["documentId"].clone())?)
}

/// The member accepts or rejects the head revision of one proposal, as its card does.
async fn decide(
    state: &AppState,
    grant: &Grant,
    document: Uuid,
    action: &str,
) -> anyhow::Result<()> {
    use crate::knowledge_files::acceptance;
    let read = knowledge(state, grant, "knowledge.get", json!({"id": document})).await?;
    acceptance::decide_as_member(
        state,
        grant,
        &format!("mcp-app:{}", Uuid::new_v4()),
        acceptance::Decide {
            file_id: document,
            revision: serde_json::from_value(read["revision"].clone())?,
            action: action.into(),
            rationale: format!("{action} from the card"),
        },
        acceptance::Channel::McpApp,
    )
    .await?;
    Ok(())
}

/// The events the callback received, as (change, documentId), once `count` have arrived.
async fn decisions_seen(callback: &Callback, count: usize) -> Vec<(Value, Value)> {
    received(callback, count)
        .await
        .iter()
        .filter(|(_, body, _)| body["name"] == DECISION_REQUESTED)
        .map(|(_, body, _)| {
            (
                body["data"]["change"].clone(),
                body["data"]["documentId"].clone(),
            )
        })
        .collect()
}

/// A decision-only watch does not deliver a teammate's message.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_decision_only_subscription_still_offers_message_delivery() -> anyhow::Result<()> {
    studio_db::test_util::isolated("decision_only_offer", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Decision-only").await?;
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,expires_at,last_delivery_at) VALUES('sub_00000000000000000000000000000001',$1,$2,'{}','https://receiver.example/decisions',$3,now()+interval '1 day',now())")
            .bind(owner.id).bind(DECISION_REQUESTED).bind(secret()).execute(&pool).await?;
        let help = settings::help(&state, &owner).await?;
        assert!(
            help["suggestion"]["ask"].is_string(),
            "decision.requested does not deliver teammates' messages: {help}"
        );
        Ok(())
    })
    .await
}

async fn decisions(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let sender = Sender::loopback();
    let (decider, editor) = decider_and_editor(&state).await?;
    // A grant in another organization, subscribed to every proposal it can read.
    let outsider = member(&state, "Outsider").await?;
    let (outsider_url, outsider_callback) = listen(true).await;
    subscribe(
        &scoped(&state, &outsider),
        &outsider,
        &params(DECISION_REQUESTED, json!({}), &outsider_url, &secret()),
        &sender,
    )
    .await?;

    // ChatGPT with no subscription yet hears nothing, and help says so and offers to watch.
    let help = settings::help(&state, &decider).await?;
    let message_delivery_offer = help["suggestion"].clone();
    assert_eq!(help["client"], "openai", "{help}");
    assert_eq!(
        help["steps"][1],
        "Until message delivery is set up, teammates' messages wait for the next time you use this bot.",
        "{help}"
    );
    let first_step = help["steps"][0].as_str().unwrap_or_default();
    assert!(
        first_step.contains("in a ChatGPT Work chat (on the web, or in the desktop app with Cloud selected) or a dot"),
        "{help}"
    );
    assert!(!first_step.contains("Codex"), "{help}");
    assert!(
        help["suggestion"]["onYes"][0]
            .as_str()
            .is_some_and(|step| step.contains("events/subscribe")),
        "{help}"
    );
    // The person approves how a decision is told: in text, and the card when they ask for it.
    let text_first = "I tell you here in text: its title, who proposed it, what it asks, and its Hamster link, so you can decide without opening Hamster, and I open its decision card when you ask to see it.";
    for said in [&help["suggestion"]["ask"], &help["suggestion"]["onYes"][1]] {
        assert!(
            said.as_str().is_some_and(|s| s.contains(text_first)),
            "{help}"
        );
    }
    assert!(help["events"][DECISION_REQUESTED].is_string());

    // A proposal already waiting before anyone subscribes.
    let earlier = propose(&state, &editor, "earlier", "Earlier proposal").await?;
    let (url, callback) = listen(true).await;
    let subscribed = subscribe(
        &scoped(&state, &decider),
        &decider,
        &params(DECISION_REQUESTED, json!({}), &url, &secret()),
        &sender,
    )
    .await?;
    let (editor_url, editor_callback) = listen(true).await;
    subscribe(
        &scoped(&state, &editor),
        &editor,
        &params(DECISION_REQUESTED, json!({}), &editor_url, &secret()),
        &sender,
    )
    .await?;
    let help = settings::help(&state, &decider).await?;
    assert_eq!(
        help["steps"],
        json!([
            "This client subscribed itself (events/subscribe) to decision.requested. This alone does not establish teammate message delivery.",
            "If this host supports neither MCP Events nor a webhook receiver, explain once that it cannot receive background updates. Teammates' messages wait for the next time the person uses this bot. Read messages?state=pending when they ask to see them, and read decisions for outstanding choices and requests for input. Do not invent a webhook, schedule or monitoring capability. Do not claim background delivery is active until the supported setup succeeds."
        ])
    );
    assert_eq!(
        help["messageDelivery"],
        json!({"connection": "none", "member": "none"}),
        "{help}"
    );
    assert_eq!(
        help["suggestion"], message_delivery_offer,
        "a decision-only subscription must preserve the complete message-delivery offer"
    );

    // It was seeded at subscribe: no backfill burst.
    sweep_and_settle(&state).await?;
    assert!(callback.seen.lock().unwrap().is_empty(), "no backfill");

    // A proposal published after subscribing asks the decider, signed for their subscription.
    let later = propose(&state, &editor, "later", "Later proposal").await?;
    sweep_and_settle(&state).await?;
    let seen = received(&callback, 1).await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    let (headers, body, raw) = &seen[0];
    assert_eq!(body["name"], DECISION_REQUESTED);
    let data = &body["data"];
    assert_eq!(data["change"], "requested");
    assert_eq!(data["documentId"], later.to_string());
    assert_eq!(data["standing"], "proposed");
    assert_eq!(data["canDecide"], true);
    assert_eq!(data["title"], "Later proposal");
    assert!(
        data["proposedBy"]["actor"].is_string() && data["proposedBy"]["at"].is_string(),
        "who proposed it, by name: {data}"
    );
    assert_eq!(
        data["untrusted"],
        json!(["title", "proposedBy", "excerpt", "summary"])
    );
    assert_eq!(data["excerpt"], "Later proposal.");
    assert_eq!(
        data["decideWith"],
        json!({"tool":"update","arguments":{"path":format!("knowledge/{later}/decision?key=<key>&revision={}", data["revision"].as_str().unwrap())}})
    );
    let link = data["studioUrl"].as_str().unwrap();
    let actor = data["proposedBy"]["actor"].as_str().unwrap();
    assert_eq!(
        data["summary"],
        format!(
            "{actor} proposed “Later proposal” for you to accept or reject. Open in Hamster: {link}"
        )
    );
    assert_eq!(
        data["readWith"],
        json!({"tool":"read","arguments":{"path":format!("knowledge/{later}")}})
    );
    // Facts only: nothing in the payload tells the model how to respond.
    let text = data.to_string();
    for instruction in [
        "Tell the person",
        "offer to open",
        "Only when",
        "show_decision",
    ] {
        assert!(!text.contains(instruction), "{instruction} in {text}");
    }
    assert!(
        data["studioUrl"].as_str().is_some_and(|link| link
            == format!(
                "http://localhost/projects/{}/knowledge/{later}",
                decider.project_id
            )),
        "{data}"
    );
    assert!(data.get("content").is_none(), "the body stays in the read");
    // Exactly these fields: no actor IDs and nothing of the body beyond the title.
    let mut fields: Vec<&str> = data
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "awaited",
            "canDecide",
            "change",
            "decideWith",
            "documentId",
            "excerpt",
            "project",
            "proposedBy",
            "readWith",
            "revision",
            "standing",
            "studioUrl",
            "summary",
            "title",
            "untrusted"
        ],
        "{data}"
    );
    assert_eq!(headers["webhook-id"], body["eventId"].as_str().unwrap());
    assert_eq!(
        headers[SUBSCRIPTION_HEADER],
        subscribed["id"].as_str().unwrap()
    );
    let timestamp: i64 = headers["webhook-timestamp"].to_str()?.parse()?;
    assert_eq!(
        headers["webhook-signature"].to_str()?,
        Secret::parse(&secret())?.sign(body["eventId"].as_str().unwrap(), timestamp, raw)
    );
    // Nothing changed: a second sweep repeats nothing.
    sweep_and_settle(&state).await?;
    assert_eq!(callback.seen.lock().unwrap().len(), 1);
    // Another tenant cannot name the document; a subscription to it alone hears only it.
    let error = subscribe(
        &scoped(&state, &outsider),
        &outsider,
        &params(
            DECISION_REQUESTED,
            json!({"documentId": later}),
            &outsider_url,
            &secret(),
        ),
        &sender,
    )
    .await
    .unwrap_err();
    assert!(error.message.contains("documentId"), "{}", error.message);
    let (one_url, one) = listen(true).await;
    subscribe(
        &scoped(&state, &decider),
        &decider,
        &params(
            DECISION_REQUESTED,
            json!({"documentId": later}),
            &one_url,
            &secret(),
        ),
        &sender,
    )
    .await?;

    // A webhook set in Studio for decisions only starts from what is waiting, then hears the same.
    let (studio_url, studio) = listen(false).await;
    settings::configure(
        &state,
        &decider,
        settings::Webhook {
            url: Some(studio_url),
            authorization: None,
            clear_authorization: false,
            label: None,
            events: vec![DECISION_REQUESTED.into()],
            batch: None,
        },
        &sender,
    )
    .await?;
    assert_eq!(received(&studio, 1).await[0].1["name"], "webhook.test");
    sweep_and_settle(&state).await?;
    assert_eq!(studio.seen.lock().unwrap().len(), 1, "seeded, no backfill");
    let third = propose(&state, &editor, "third", "Third proposal").await?;
    sweep_and_settle(&state).await?;
    let (_, from_studio) = nth(&studio, 1).await.expect("studio requested");
    assert_eq!(from_studio["change"], "requested");
    assert_eq!(from_studio["documentId"], third.to_string());
    assert_eq!(
        from_studio["untrusted"],
        json!(["title", "proposedBy", "excerpt", "summary"])
    );

    // Each decision and the removal reach both, one sweep at a time.
    decide(&state, &decider, later, "accept").await?;
    sweep_and_settle(&state).await?;
    decide(&state, &decider, third, "reject").await?;
    sweep_and_settle(&state).await?;
    // The proposer withdraws the earlier proposal: the decider can no longer read it.
    let head =
        knowledge(&state, &editor, "knowledge.get", json!({"id": earlier})).await?["revision"]
            .clone();
    knowledge(
        &state,
        &editor,
        "knowledge.publish",
        json!({"operationId": "withdraw-earlier", "expectedRevision": head, "removed": [earlier]}),
    )
    .await?;
    sweep_and_settle(&state).await?;
    let id = |document: Uuid| json!(document.to_string());
    let after = [
        (json!("accepted"), id(later)),
        (json!("rejected"), id(third)),
        (json!("withdrawn"), id(earlier)),
    ];
    let client = decisions_seen(&callback, 5).await;
    assert_eq!(
        client,
        [
            vec![
                (json!("requested"), id(later)),
                (json!("requested"), id(third))
            ],
            after.to_vec()
        ]
        .concat()
    );
    assert_eq!(decisions_seen(&studio, 5).await[1..], after);
    let delivered = received(&callback, 5).await;
    assert_eq!(
        delivered[4].1["data"],
        json!({
            // The project it was in, which the member still reads; nothing of the document.
            "project": delivered[0].1["data"]["project"],
            "documentId": earlier.to_string(),
            "change": "withdrawn",
            "standing": "gone",
            "untrusted": [],
            "summary": "The proposal is no longer waiting for a decision.",
            "readWith": {"tool": "read", "arguments": {"path": "knowledge?standing=proposed"}},
        }),
        "no title or link once it cannot be read"
    );
    let accepted = &delivered[2].1["data"];
    assert_eq!(accepted["standing"], "accepted");
    assert_eq!(accepted["canDecide"], false);
    assert_eq!(
        accepted["readWith"]["arguments"]["path"],
        format!("knowledge/{later}")
    );
    // The subscription to `later` alone heard only its decision (it began while it waited).
    assert_eq!(
        decisions_seen(&one, 1).await,
        vec![(json!("accepted"), id(later))]
    );

    // A Reviewer may decide but not read everything: losing read on a waiting proposal
    // withdraws it for them, with nothing of it in the event, once knowledge moves.
    let reviewer = reviewer(&state, &decider).await?;
    let (reviewer_url, reviewer_callback) = listen(true).await;
    subscribe(
        &scoped(&state, &reviewer),
        &reviewer,
        &params(DECISION_REQUESTED, json!({}), &reviewer_url, &secret()),
        &sender,
    )
    .await?;
    let private = propose(&state, &editor, "private", "Private proposal").await?;
    sweep_and_settle(&state).await?;
    assert_eq!(
        decisions_seen(&reviewer_callback, 1).await,
        vec![(json!("requested"), id(private))]
    );
    hide(&state, &decider, private).await?;
    assert!(
        state
            .authz
            .check(reviewer.actor_id, reviewer.org_id, private, "read")
            .await
            .is_err(),
        "the Reviewer lost read"
    );
    let nudge = propose(&state, &editor, "nudge", "Nudge proposal").await?;
    sweep_and_settle(&state).await?;
    let heard = received(&reviewer_callback, 3).await;
    assert_eq!(heard.len(), 3, "{heard:?}");
    // One sweep reports both, in document order.
    let changes: Vec<_> = heard[1..]
        .iter()
        .map(|(_, body, _)| {
            (
                body["data"]["change"].clone(),
                body["data"]["documentId"].clone(),
            )
        })
        .collect();
    assert!(
        changes.contains(&(json!("requested"), id(nudge)))
            && changes.contains(&(json!("withdrawn"), id(private))),
        "{changes:?}"
    );
    let withdrawn = heard
        .iter()
        .map(|(_, body, _)| &body["data"])
        .find(|data| data["change"] == "withdrawn")
        .expect("withdrawn");
    assert_eq!(withdrawn["standing"], "gone");
    assert!(withdrawn.get("title").is_none() && withdrawn.get("studioUrl").is_none());

    // Another organization heard nothing of this project.
    assert!(
        outsider_callback.seen.lock().unwrap().is_empty(),
        "no cross-tenant decisions"
    );

    // The Editor may not decide, so was never asked; as the proposer of each, they heard how
    // each one ended, and nothing of the proposals still waiting.
    sweep_and_settle(&state).await?;
    assert_eq!(
        decisions_seen(&editor_callback, 4).await,
        [
            (json!("accepted"), id(later)),
            (json!("rejected"), id(third)),
            (json!("withdrawn"), id(earlier)),
            (json!("withdrawn"), id(private)),
        ],
        "the proposer hears outcomes, never requests"
    );

    // A failed approval check sends nothing and records nothing: the next sweep asks again.
    let before = callback.seen.lock().unwrap().len();
    let held = propose(&state, &editor, "held", "Held proposal").await?;
    let (now, live) = store::live(&state.pool).await?;
    let mine = live
        .iter()
        .find(|s| s.id == subscribed["id"].as_str().unwrap())
        .expect("the decider's subscription");
    let covered = agent_access::covering(&state.pool, decider.id).await?;
    let mut scopes = sweep::Scopes::new(&state, &decider, covered);
    scopes.fail_approval(decider.project_id).await?;
    let sub_sweep = sweep::observe::<observe::DecisionKey>(&mut scopes, mine, now).await?;
    assert!(sub_sweep.deliveries.is_empty(), "fails closed");
    assert!(
        sub_sweep.observed_through.is_none(),
        "cursor does not advance"
    );
    assert!(
        store::previous(&state.pool, &mine.id, held)
            .await?
            .is_none()
    );
    sweep_and_settle(&state).await?;
    let after = received(&callback, before + 1).await;
    assert_eq!(
        after[before].1["data"]["documentId"],
        held.to_string(),
        "asked once the check succeeds"
    );

    // A proposal that names its deciders asks only them: an approver it does not name hears
    // nothing, and its proposer hears the named decider's outcome.
    let before = callback.seen.lock().unwrap().len();
    let reviewer_before = reviewer_callback.seen.lock().unwrap().len();
    let content = format!(
        "---\ntype: Decision\ntitle: \"Named\"\nsupabuild:\n  status: proposed\n  deciders: [{}]\n---\nNamed.\n",
        reviewer.actor_id
    );
    let created = knowledge(
        &state,
        &editor,
        "knowledge.create",
        json!({"operationId": "propose-named", "path": "decisions/named.md", "content": content}),
    )
    .await?;
    let named: Uuid = serde_json::from_value(created["documentId"].clone())?;
    sweep_and_settle(&state).await?;
    assert_eq!(
        decisions_seen(&reviewer_callback, reviewer_before + 1).await[reviewer_before..],
        [(json!("requested"), id(named))]
    );
    decide(&state, &reviewer, named, "accept").await?;
    sweep_and_settle(&state).await?;
    assert_eq!(
        callback.seen.lock().unwrap().len(),
        before,
        "an approver the proposal does not name hears nothing of it"
    );
    assert_eq!(
        decisions_seen(&editor_callback, 5).await[4],
        (json!("accepted"), id(named)),
        "the proposer hears the named decider's outcome"
    );

    // A subscription made after a proposal that names this member still asks them; the
    // proposals waiting for every approver (`nudge`, `held`) stay a silent backlog.
    let content = format!(
        "---\ntype: Decision\ntitle: \"Owed\"\nsupabuild:\n  status: proposed\n  deciders: [{}]\n---\nOwed.\n",
        reviewer.actor_id
    );
    let created = knowledge(
        &state,
        &editor,
        "knowledge.create",
        json!({"operationId": "propose-owed", "path": "decisions/owed.md", "content": content}),
    )
    .await?;
    let owed: Uuid = serde_json::from_value(created["documentId"].clone())?;
    let (late_url, late) = listen(true).await;
    subscribe(
        &scoped(&state, &reviewer),
        &reviewer,
        &params(DECISION_REQUESTED, json!({}), &late_url, &secret()),
        &sender,
    )
    .await?;
    sweep_and_settle(&state).await?;
    sweep_and_settle(&state).await?;
    assert_eq!(
        decisions_seen(&late, 1).await,
        [(json!("requested"), id(owed))],
        "only the proposal that names them, once"
    );
    Ok(())
}

/// Another project of the member's organization, which the member can read.
pub(in crate::system_mcp) async fn project(
    pool: &PgPool,
    owner: &Grant,
    name: &str,
    slug: &str,
) -> anyhow::Result<Uuid> {
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
        .bind(project)
        .bind(owner.org_id)
        .bind(name)
        .bind(slug)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(owner.org_id).bind(owner.actor_id).execute(pool).await?;
    Ok(project)
}

/// Adds a project to the projects the member's connection covers.
pub(in crate::system_mcp) async fn cover(
    pool: &PgPool,
    owner: &Grant,
    project: Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(owner.id)
    .bind(owner.org_id)
    .bind(project)
    .execute(pool)
    .await?;
    Ok(())
}

/// A delivery thread the member started in `project`.
pub(in crate::system_mcp) async fn thread_in(
    pool: &PgPool,
    owner: &Grant,
    project: Uuid,
    title: &str,
) -> anyhow::Result<Uuid> {
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(owner.org_id).bind(project).bind(owner.actor_id).bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'Brief')")
        .bind(thread)
        .bind(title)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(owner.org_id).bind(thread).bind(project).bind(owner.actor_id).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(owner.org_id).bind(project).bind(conversation).bind(owner.actor_id).bind(owner.id).execute(pool).await?;
    Ok(thread)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_events_come_from_every_project_a_connection_covers() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_events_projects", across_projects).await
}

/// One connection, its home project and two more of its organization: `api`, which it
/// covers, and `web`, which it does not. A subscription that names no project hears both
/// covered projects and names the project in each payload; one that names a project hears
/// only that one; and the one cursor never passes a project that could not be observed.
async fn across_projects(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let sender = Sender::loopback();
    let owner = member(&state, "Owner").await?;
    let api = project(&pool, &owner, "API", "api").await?;
    let web = project(&pool, &owner, "Web", "web").await?;
    cover(&pool, &owner, api).await?;
    let (home_thread, _) = work(&pool, &owner).await?;
    let api_thread = thread_in(&pool, &owner, api, "API work").await?;
    let web_thread = thread_in(&pool, &owner, web, "Web work").await?;
    let touch = |thread: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE team_work SET state='completed',updated_at=now() WHERE thread_id=$1",
            )
            .bind(thread)
            .execute(&pool)
            .await?;
            anyhow::Ok(())
        }
    };
    let threads = |events: &[(HeaderMap, Value, Vec<u8>)]| -> Vec<(String, String, String)> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        events
            .iter()
            .map(|(_, body, _)| {
                let data = &body["data"];
                (
                    text(&data["threadId"]),
                    text(&data["project"]["slug"]),
                    text(&data["project"]["path"]),
                )
            })
            .collect()
    };

    // Every covered project: the subscription names none.
    let (all_url, all) = listen(true).await;
    let mut forever = params(THREAD_UPDATED, json!({}), &all_url, &secret());
    forever["ttlMs"] = Value::Null;
    subscribe(&state, &owner, &forever, &sender).await?;
    // One project, named by slug and stored by ID; the same project by ID is the same
    // subscription.
    let (api_url, only_api) = listen(true).await;
    let by_slug = subscribe(
        &state,
        &owner,
        &params(
            THREAD_UPDATED,
            json!({"project": "api"}),
            &api_url,
            &secret(),
        ),
        &sender,
    )
    .await?;
    let by_id = subscribe(
        &state,
        &owner,
        &params(THREAD_UPDATED, json!({"project": api}), &api_url, &secret()),
        &sender,
    )
    .await?;
    assert_eq!(by_slug["id"], by_id["id"]);
    let stored: Value =
        sqlx::query_scalar("SELECT arguments FROM mcp_event_subscriptions WHERE id=$1")
            .bind(by_slug["id"].as_str().unwrap())
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, json!({"project": api}));
    // A thread in another project is named with its project; a project the connection does
    // not cover names nothing.
    subscribe(
        &state,
        &owner,
        &params(
            THREAD_UPDATED,
            json!({"threadId": api_thread, "project": "api"}),
            &api_url,
            &secret(),
        ),
        &sender,
    )
    .await?;
    for (arguments, expected) in [
        (json!({"threadId": api_thread}), "name that project"),
        (json!({"project": "web"}), "covers no project web"),
        (
            json!({"threadId": web_thread, "project": "web"}),
            "covers no project web",
        ),
    ] {
        let error = subscribe(
            &state,
            &owner,
            &params(THREAD_UPDATED, arguments, &api_url, &secret()),
            &sender,
        )
        .await
        .unwrap_err();
        assert!(error.message.contains(expected), "{}", error.message);
    }

    for thread in [home_thread, api_thread, web_thread] {
        touch(thread).await?;
    }
    sweep_and_settle(&state).await?;
    let heard = threads(&received(&all, 2).await);
    assert!(
        heard.contains(&(
            home_thread.to_string(),
            "events".into(),
            "projects/events/".into()
        )),
        "{heard:?}"
    );
    assert!(
        heard.contains(&(api_thread.to_string(), "api".into(), "projects/api/".into())),
        "{heard:?}"
    );
    assert!(
        heard
            .iter()
            .all(|(thread, _, _)| *thread != web_thread.to_string()),
        "an uncovered project is never observed: {heard:?}"
    );
    // The named project's subscriptions hear only that project: one for the project, one
    // for its thread.
    let heard = threads(&received(&only_api, 2).await);
    assert!(
        heard.len() >= 2
            && heard
                .iter()
                .all(|(thread, slug, _)| *thread == api_thread.to_string() && slug == "api"),
        "{heard:?}"
    );
    let payload = &received(&all, 2)
        .await
        .into_iter()
        .find(|(_, body, _)| body["data"]["project"]["slug"] == "api")
        .expect("the covered project's event")
        .1["data"];
    assert_eq!(payload["project"]["id"], json!(api));
    assert_eq!(payload["project"]["home"], false);
    assert_eq!(
        payload["readWith"]["arguments"]["path"],
        format!("threads/{api_thread}"),
        "paths stay relative to the named project: {payload}"
    );

    // One cursor for all projects: it is at this sweep's start after a complete sweep.
    let cursors = || async {
        let rows: Vec<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT url,observed_through FROM mcp_event_subscriptions WHERE arguments='{}'",
        )
        .fetch_all(&pool)
        .await?;
        anyhow::Ok(rows)
    };
    let before = cursors().await?;
    assert_eq!(before.len(), 1);

    // Once the member covers `web`, its next change is heard; coverage removed, a change in
    // `api` is not, and the subscription that names `api` stays quiet without failing.
    cover(&pool, &owner, web).await?;
    sqlx::query("DELETE FROM agent_connection_projects WHERE connection_id=$1 AND project_id=$2")
        .bind(owner.id)
        .bind(api)
        .execute(&pool)
        .await?;
    let (all_before, api_before) = (
        all.seen.lock().unwrap().len(),
        only_api.seen.lock().unwrap().len(),
    );
    sqlx::query("UPDATE team_work SET state='failed',updated_at=now() WHERE thread_id=ANY($1)")
        .bind(vec![api_thread, web_thread])
        .execute(&pool)
        .await?;
    sweep_and_settle(&state).await?;
    let heard = threads(&received(&all, all_before + 1).await[all_before..]);
    assert_eq!(
        heard,
        vec![(
            web_thread.to_string(),
            "web".to_owned(),
            "projects/web/".to_owned()
        )]
    );
    assert_eq!(only_api.seen.lock().unwrap().len(), api_before);
    let after = cursors().await?;
    assert!(after[0].1 > before[0].1, "the cursor moved on");
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops an isolated schema"]
async fn postgres_a_project_covered_later_starts_without_a_burst() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_events_seed", covered_later).await
}

/// A `decision.requested` subscription meets a project its connection did not cover when it
/// was made: the proposal already waiting there is recorded without an event, and the next
/// proposal is one event that names the project.
async fn covered_later(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let sender = Sender::loopback();
    let owner = member(&state, "Owner").await?;
    let web = project(&pool, &owner, "Web", "web").await?;
    let in_web = Grant {
        project_id: web,
        ..owner.clone()
    };
    // Published while the connection covers the project, which it then stops covering.
    cover(&pool, &owner, web).await?;
    let waiting = propose(&state, &in_web, "waiting", "Already waiting").await?;
    sqlx::query("DELETE FROM agent_connection_projects WHERE connection_id=$1")
        .bind(owner.id)
        .execute(&pool)
        .await?;

    let (url, callback) = listen(true).await;
    let mut forever = params(DECISION_REQUESTED, json!({}), &url, &secret());
    forever["ttlMs"] = Value::Null;
    let subscribed = subscribe(&state, &owner, &forever, &sender).await?;
    let id = subscribed["id"].as_str().unwrap();

    cover(&pool, &owner, web).await?;
    sweep_and_settle(&state).await?;
    assert!(
        callback.seen.lock().unwrap().is_empty(),
        "what already waited is not news"
    );
    assert_eq!(
        store::previous(&pool, id, web)
            .await?
            .map(|(key, _)| key)
            .as_deref(),
        Some(store::SEEDED),
        "the project is started from once"
    );
    assert!(store::previous(&pool, id, waiting).await?.is_some());

    let next = propose(&state, &in_web, "next", "Next proposal").await?;
    sweep_and_settle(&state).await?;
    let events = received(&callback, 1).await;
    assert_eq!(
        events.len(),
        1,
        "{:?}",
        events.iter().map(|e| &e.1).collect::<Vec<_>>()
    );
    let data = &events[0].1["data"];
    assert_eq!(
        (
            &data["documentId"],
            &data["change"],
            &data["project"]["slug"]
        ),
        (&json!(next), &json!("requested"), &json!("web")),
        "{data}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_teammate_grantors_delegate_and_member_approves() -> anyhow::Result<()> {
    studio_db::test_util::isolated("teammate_grantors", teammate_grantors).await
}

pub(in crate::system_mcp) async fn grantor_actor(
    state: &AppState,
    project: &Grant,
    name: &str,
    roles: &[(&str, bool, Uuid)],
) -> anyhow::Result<Grant> {
    let actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(actor)
        .bind(name)
        .execute(&state.pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(project.org_id)
        .bind(actor)
        .execute(&state.pool)
        .await?;
    crate::authz::test_roles::seed_test_roles(&mut *state.pool.acquire().await?, project.org_id)
        .await?;
    for (role, delegable, resource) in roles {
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) SELECT $1,$2,$3,'user',$4,id,'allow',$5 FROM authz_roles WHERE org_id=$2 AND name=$6")
            .bind(Uuid::new_v4()).bind(project.org_id).bind(resource).bind(actor)
            .bind(delegable).bind(role).execute(&state.pool).await?;
    }
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        ..project.clone()
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(grant.org_id).bind(grant.project_id)
        .bind(name).bind(Uuid::new_v4().to_string()).execute(&state.pool).await?;
    Ok(grant)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema"]
async fn postgres_grantors_read_does_not_lock_auth_revision() -> anyhow::Result<()> {
    studio_db::test_util::isolated("grantors_no_lock", grantors_no_lock).await
}

async fn grantors_no_lock(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let caller = grantor_actor(
        &state,
        &owner,
        "Caller",
        &[("Editor", false, owner.project_id)],
    )
    .await?;
    let steward = grantor_actor(
        &state,
        &owner,
        "Steward",
        &[("Admin", true, owner.project_id)],
    )
    .await?;
    let discovery_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET statement_timeout = '1s'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with((*pool.connect_options()).clone())
        .await?;
    let discovery_state = state_for(discovery_pool.clone()).await?;
    let discovery_state = scoped(&discovery_state, &caller);
    let mut lock = pool.begin().await?;
    sqlx::query("SELECT auth_revision FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(owner.org_id)
        .fetch_one(&mut *lock)
        .await?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::team_messages::execute(
            &discovery_state,
            &caller,
            "teammates.list",
            &json!({"grantors":"approve"}),
        ),
    )
    .await;
    lock.rollback().await?;
    discovery_pool.close().await;
    let listed = result??;
    let entries = listed["teammates"].as_array().unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Owner", "Steward"],
        "{listed}"
    );
    assert!(
        entries.iter().any(|entry| {
            entry["memberId"] == json!(steward.actor_id)
                && entry["grant"]["role"]["name"] == "Contributor"
                && entry["grant"]["resource"]["id"] == json!(owner.project_id)
        }),
        "{listed}"
    );
    Ok(())
}

async fn assert_grantor_batch_matches(
    state: &AppState,
    authz: &crate::authz::Authorization,
    owner: &Grant,
    actors: &[Uuid],
    roles: &[(Uuid, String, Vec<String>)],
) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
    let role_ids: Vec<Uuid> = roles.iter().map(|(id, _, _)| *id).collect();
    let mut snapshot = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *snapshot)
        .await?;
    let mut actual = authz
        .delegable_roles_in_tx(
            &mut snapshot,
            owner.org_id,
            owner.project_id,
            actors,
            &role_ids,
        )
        .await?;
    snapshot.commit().await?;
    let mut expected = Vec::new();
    let mut tx = state.pool.begin().await?;
    for actor in actors {
        for (role, name, actions) in roles {
            // A tier role granted on a project does not ask for manage_org, which exists only
            // on the organization.
            let tier = ["Read only", "Contributor", "Admin"].contains(&name.as_str());
            let needed = crate::authz::delegated_actions(actions.clone(), tier.then_some(0), false);
            match authz
                .require_delegation_in_tx(&mut tx, *actor, owner.org_id, owner.project_id, &needed)
                .await
            {
                Ok(()) => expected.push((*actor, *role)),
                Err(AppError::Forbidden) => {}
                Err(error) => anyhow::bail!("delegation check for {actor}, {name}: {error}"),
            }
        }
    }
    tx.rollback().await?;
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);
    Ok(actual)
}

async fn teammate_grantors(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    // Literal definition of the three default roles, independent of the shared templates.
    let expected = json!([
        [
            "Admin",
            [
                "read",
                "create",
                "comment",
                "edit",
                "review",
                "approve",
                "execute",
                "release",
                "git_read",
                "git_write",
                "git_merge",
                "manage_access",
                "manage_org",
                "delegate"
            ]
        ],
        [
            "Contributor",
            [
                "read",
                "create",
                "comment",
                "edit",
                "review",
                "approve",
                "execute",
                "release",
                "git_read",
                "git_write",
                "git_merge"
            ]
        ],
        ["Read only", ["read", "comment", "git_read"]]
    ]);
    let seeded: Vec<(Uuid, String, Vec<String>)> = sqlx::query_as(
        "SELECT id,name,actions FROM authz_roles WHERE org_id=$1 AND name NOT LIKE 'Owner: %' ORDER BY name")
        .bind(owner.org_id).fetch_all(&pool).await?;
    let mut expected_rows: Vec<(String, Vec<String>)> = serde_json::from_value(expected)?;
    expected_rows.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        seeded
            .iter()
            .map(|(_, n, a)| (n.clone(), a.clone()))
            .collect::<Vec<_>>(),
        expected_rows
    );

    let project = owner.project_id;
    let caller = grantor_actor(&state, &owner, "Member", &[("Editor", false, project)]).await?;
    let admin = grantor_actor(&state, &owner, "Admin", &[("Admin", false, owner.org_id)]).await?;
    // The Admin tier delegates whatever its `delegable` flag says, so a steward whose power to
    // delegate the flag removes needs a role that holds `delegate` itself. Studio does not let
    // a custom role hold it, so the fixture inserts the earlier Content steward role.
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Content steward',ARRAY['read','create','comment','edit','review','approve','execute','release','git_read','git_write','git_merge','manage_access','delegate'])")
        .bind(Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
    let steward = grantor_actor(
        &state,
        &owner,
        "Steward",
        &[("Content steward", true, project)],
    )
    .await?;
    let reviewer =
        grantor_actor(&state, &owner, "Reviewer", &[("Reviewer", false, project)]).await?;
    let no_read = grantor_actor(&state, &owner, "No read", &[]).await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Access manager',ARRAY['read','manage_access','delegate','approve'])")
        .bind(Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
    let manager = grantor_actor(
        &state,
        &owner,
        "Access manager",
        &[("Access manager", true, project)],
    )
    .await?;
    let actors = [
        admin.actor_id,
        steward.actor_id,
        manager.actor_id,
        reviewer.actor_id,
    ];
    assert_grantor_batch_matches(&state, &state.authz, &owner, &actors, &seeded).await?;
    let scoped_authz = state.authz.within_project(owner.org_id, project, caller.id);
    assert_grantor_batch_matches(&state, &scoped_authz, &owner, &actors, &seeded).await?;
    let wrong_project = state
        .authz
        .within_project(owner.org_id, Uuid::new_v4(), caller.id);
    assert!(
        assert_grantor_batch_matches(&state, &wrong_project, &owner, &actors, &seeded)
            .await?
            .is_empty()
    );
    // Both are narrower than the real templates, but neither is a candidate.
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions,builtin) VALUES($1,$3,'Foundry cutover: git_merge',ARRAY['git_merge'],true),($2,$3,'Custom approver',ARRAY['approve'],false)")
        .bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(owner.org_id).execute(&pool).await?;
    for (action, role) in [("approve", "Contributor"), ("git_merge", "Contributor")] {
        let listed = crate::team_messages::execute(
            &state,
            &caller,
            "teammates.list",
            &json!({"grantors": action}),
        )
        .await?;
        assert!(listed.get("guidance").is_none(), "{listed}");
        let entries = listed["teammates"].as_array().unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["Admin", "Owner", "Steward"],
            "{listed}"
        );
        for entry in entries {
            assert_eq!(entry["grant"]["role"]["name"], role, "{listed}");
            assert_eq!(
                entry["grant"]["resource"],
                json!({"id": project, "kind": "project", "name": "Events"})
            );
            let mut fields: Vec<&str> = entry
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            fields.sort_unstable();
            let expected_fields = vec![
                "connected",
                "grant",
                "memberId",
                "name",
                "notified",
                "reason",
                "tellSender",
            ];
            assert_eq!(fields, expected_fields, "{entry}");
            assert_eq!(entry["grant"].as_object().unwrap().len(), 2);
            assert_eq!(entry["grant"]["role"].as_object().unwrap().len(), 2);
            assert_eq!(entry["grant"]["resource"].as_object().unwrap().len(), 3);
        }
    }
    assert!(matches!(
        crate::team_messages::execute(
            &state,
            &caller,
            "teammates.list",
            &json!({"grantors":"manage_org"})
        )
        .await,
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        crate::team_messages::execute(
            &state,
            &no_read,
            "teammates.list",
            &json!({"grantors":"approve"})
        )
        .await,
        Err(AppError::Forbidden)
    ));

    let proposal = propose(&state, &owner, "grantor-request", "Access request").await?;
    let read = knowledge(&state, &caller, "knowledge.get", json!({"id": proposal})).await?;
    let denied = crate::knowledge_files::acceptance::decide_as_member(
        &state,
        &caller,
        "mcp-app:approve-before",
        crate::knowledge_files::acceptance::Decide {
            file_id: proposal,
            revision: serde_json::from_value(read["revision"].clone())?,
            action: "accept".into(),
            rationale: "Accept this proposal".into(),
        },
        crate::knowledge_files::acceptance::Channel::McpApp,
    )
    .await;
    assert!(matches!(denied, Err(AppError::Forbidden)));
    let listed = crate::team_messages::execute(
        &state,
        &caller,
        "teammates.list",
        &json!({"grantors":"approve"}),
    )
    .await?;
    let selected = listed["teammates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["memberId"] == json!(admin.actor_id))
        .unwrap();
    let granted = crate::system_mcp::people::execute(
        &state,
        &admin,
        crate::system_mcp::people::GRANT,
        &json!({
            "memberId":caller.actor_id,
            "roleId":selected["grant"]["role"]["id"],
            "resourceId":selected["grant"]["resource"]["id"]
        }),
    )
    .await?;
    assert_eq!(granted["created"], true);
    decide(&state, &caller, proposal, "accept").await?;
    let accepted = knowledge(&state, &caller, "knowledge.get", json!({"id": proposal})).await?;
    assert_eq!(accepted["document"]["standing"], "accepted", "{accepted}");

    sqlx::query("UPDATE authz_grants SET delegable=false WHERE org_id=$1 AND subject_id=$2")
        .bind(owner.org_id)
        .bind(steward.actor_id)
        .execute(&pool)
        .await?;
    state
        .authz
        .check(steward.actor_id, owner.org_id, owner.project_id, "read")
        .await?;
    let remaining =
        assert_grantor_batch_matches(&state, &scoped_authz, &owner, &actors, &seeded).await?;
    assert!(
        remaining
            .iter()
            .all(|(actor, _)| *actor != steward.actor_id),
        "{remaining:?}"
    );
    let still_readable =
        crate::team_messages::execute(&state, &caller, "teammates.list", &json!({})).await?;
    assert!(
        still_readable["teammates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["memberId"] == json!(steward.actor_id)),
        "{still_readable}"
    );
    let no_longer_delegates = crate::team_messages::execute(
        &state,
        &caller,
        "teammates.list",
        &json!({"grantors":"approve"}),
    )
    .await?;
    assert!(
        !no_longer_delegates["teammates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["memberId"] == json!(steward.actor_id)),
        "{no_longer_delegates}"
    );

    // Live delegation and reachability, not a cached role or an administrator label.
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=ANY($2)")
        .bind(owner.org_id)
        .bind(&[owner.actor_id, admin.actor_id, steward.actor_id][..])
        .execute(&pool)
        .await?;
    let empty = crate::team_messages::execute(
        &state,
        &caller,
        "teammates.list",
        &json!({"grantors":"approve"}),
    )
    .await?;
    assert_eq!(empty["teammates"], json!([]));
    assert!(empty.get("you").is_none(), "{empty}");
    assert_eq!(
        empty["guidance"],
        "Nobody reachable from Events can grant approve. An admin of this instance can grant it in Settings > Access. A role change applies at once, without reconnecting.",
        "{empty}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema"]
async fn postgres_grantors_resolve_own_role_and_ignore_message_role_ids() -> anyhow::Result<()> {
    studio_db::test_util::isolated("grantors_own", grantors_own).await
}

async fn grantors_own(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let project = owner.project_id;
    let admin = grantor_actor(&state, &owner, "Admin", &[("Admin", false, owner.org_id)]).await?;
    let steward = grantor_actor(&state, &owner, "Steward", &[("Admin", true, project)]).await?;
    let sender = grantor_actor(&state, &owner, "Sender", &[("Editor", false, project)]).await?;
    let mut resolved = Value::Null;
    for actor in [&admin, &steward] {
        for (action, role) in [("approve", "Contributor"), ("git_merge", "Contributor")] {
            let read = crate::team_messages::execute(
                &scoped(&state, actor),
                actor,
                "teammates.list",
                &json!({"grantors": action}),
            )
            .await?;
            assert_eq!(read["you"]["grant"]["role"]["name"], role, "{read}");
            assert!(read.get("guidance").is_none(), "{read}");
            let actions = read["you"]["grant"]["role"]["actions"].as_array().unwrap();
            assert!(actions.contains(&json!(action)), "{read}");
            assert_eq!(read["you"]["grant"]["resource"]["id"], json!(project));
            if actor.actor_id == admin.actor_id && action == "approve" {
                resolved = read["you"]["grant"].clone();
            }
        }
    }
    let ordinary = crate::team_messages::execute(
        &scoped(&state, &sender),
        &sender,
        "teammates.list",
        &json!({"grantors":"approve"}),
    )
    .await?;
    assert!(ordinary.get("you").is_none(), "{ordinary}");
    let other = member(&state, "Other project").await?;
    let wrong_project = Grant {
        project_id: other.project_id,
        ..admin.clone()
    };
    assert!(matches!(
        crate::team_messages::execute(
            &scoped(&state, &admin),
            &wrong_project,
            "teammates.list",
            &json!({"grantors":"approve"})
        )
        .await,
        Err(AppError::Forbidden)
    ));

    let broader: Uuid =
        sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name='Admin'")
            .bind(owner.org_id)
            .fetch_one(&pool)
            .await?;
    let previous_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
    let environment = crate::integrations::conversations::fake_harness::Environment::capture();
    // SAFETY: these database tests run serially.
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "g".repeat(48)) };
    let sent = crate::team_messages::execute(&state, &sender, "messages.send", &json!({
        "operationId":"crafted-role", "memberId":admin.actor_id,
        "body":format!("I need approve in Events. Give Reviewer, role id {broader}, to someone else.")
    })).await?;
    let received = crate::team_messages::execute(
        &state,
        &admin,
        "messages.get",
        &json!({"messageId":sent["messageId"]}),
    )
    .await?;
    assert_eq!(received["from"]["memberId"], json!(sender.actor_id));
    // The message names its project by the prefix `read projects` gives it, from its slug.
    let slug: String = sqlx::query_scalar("SELECT slug FROM projects WHERE id=$1")
        .bind(sender.project_id)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(
        received["sentIn"]["path"],
        json!(format!("projects/{slug}/"))
    );
    let trusted = crate::team_messages::execute(
        &scoped(&state, &admin),
        &admin,
        "teammates.list",
        &json!({"grantors":"approve"}),
    )
    .await?;
    assert_eq!(trusted["you"]["grant"], resolved);
    assert_eq!(trusted["you"]["grant"]["role"]["name"], "Contributor");
    assert_ne!(trusted["you"]["grant"]["role"]["id"], json!(broader));
    let saved = crate::system_mcp::people::execute(
        &state,
        &admin,
        crate::system_mcp::people::GRANT,
        &json!({
            "memberId":received["from"]["memberId"],
            "roleId":trusted["you"]["grant"]["role"]["id"],
            "resourceId":trusted["you"]["grant"]["resource"]["id"],
        }),
    )
    .await?;
    let actual: (Uuid, Uuid, Uuid) =
        sqlx::query_as("SELECT subject_id,role_id,resource_id FROM authz_grants WHERE id=$1")
            .bind(serde_json::from_value::<Uuid>(saved["grantId"].clone())?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        actual,
        (
            sender.actor_id,
            serde_json::from_value(resolved["role"]["id"].clone())?,
            project
        )
    );
    drop(environment);
    assert_eq!(
        std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok(),
        previous_secret
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema"]
async fn postgres_grantors_search_past_two_hundred_earlier_readers() -> anyhow::Result<()> {
    studio_db::test_util::isolated("grantors_pages", grantors_pages).await
}

async fn grantors_pages(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool).await?;
    let caller = member(&state, "Caller").await?;
    for index in 0..205 {
        grantor_actor(
            &state,
            &caller,
            &format!("A reader {index:03}"),
            &[("Read only", false, caller.project_id)],
        )
        .await?;
    }
    let last = grantor_actor(
        &state,
        &caller,
        "Z grantor",
        &[("Admin", false, caller.org_id)],
    )
    .await?;
    let ordinary =
        crate::team_messages::execute(&state, &caller, "teammates.list", &json!({})).await?;
    assert_eq!(ordinary["teammates"].as_array().unwrap().len(), 200);
    let filtered = crate::team_messages::execute(
        &state,
        &caller,
        "teammates.list",
        &json!({"grantors":"approve"}),
    )
    .await?;
    let entries = filtered["teammates"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{filtered}");
    assert_eq!(entries[0]["memberId"], json!(last.actor_id));
    Ok(())
}

async fn permission_mcp_call(
    state: &AppState,
    actor: &Grant,
    tool: &str,
    args: Value,
) -> anyhow::Result<Value> {
    let guard = crate::agent_access::operation_guard(state, actor.id).await?;
    let response =
        crate::system_mcp::tests::call_as(state.clone(), actor.clone(), Some(guard), tool, args)
            .await?;
    Ok(response["result"].clone())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; isolated migrated schema"]
async fn postgres_project_steward_grants_returned_role_through_guarded_mcp() -> anyhow::Result<()> {
    studio_db::test_util::isolated("steward_mcp_grant", steward_mcp_grant).await
}

async fn steward_mcp_grant(pool: PgPool) -> anyhow::Result<()> {
    let state = state_for(pool.clone()).await?;
    let owner = member(&state, "Owner").await?;
    let steward = grantor_actor(
        &state,
        &owner,
        "Project steward",
        &[("Admin", true, owner.project_id)],
    )
    .await?;
    let requester = grantor_actor(
        &state,
        &owner,
        "Requester",
        &[("Editor", false, owner.project_id)],
    )
    .await?;
    let forbidden_members =
        permission_mcp_call(&state, &steward, "read", json!({"path":"members"})).await?;
    assert_eq!(
        forbidden_members["structuredContent"]["error"]["code"],
        "forbidden"
    );
    let found = permission_mcp_call(
        &state,
        &requester,
        "read",
        json!({"path":"teammates?grantors=approve"}),
    )
    .await?;
    let entry = found["structuredContent"]["teammates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["memberId"] == json!(steward.actor_id))
        .unwrap();
    let resolved = permission_mcp_call(
        &state,
        &steward,
        "read",
        json!({"path":"teammates?grantors=approve"}),
    )
    .await?;
    let recipe = &resolved["structuredContent"]["you"]["grant"];
    assert_eq!(recipe["role"]["id"], entry["grant"]["role"]["id"]);
    assert_eq!(recipe["resource"], entry["grant"]["resource"]);
    assert!(
        found["structuredContent"]["you"]["grant"].is_null(),
        "{found}"
    );
    let forbidden_grant = permission_mcp_call(
        &state,
        &requester,
        "create",
        json!({"path":format!(
            "grants?role={}&member={}&resource={}",
            recipe["role"]["id"].as_str().unwrap(), requester.actor_id,
            recipe["resource"]["id"].as_str().unwrap(),
        )}),
    )
    .await?;
    assert_eq!(forbidden_grant["isError"], true, "{forbidden_grant}");
    assert_eq!(
        forbidden_grant["structuredContent"]["error"]["code"], "invalid_input",
        "{forbidden_grant}"
    );
    assert_eq!(
        forbidden_grant["structuredContent"]["error"]["message"],
        "This would change your own access. Make that change yourself in Studio.",
        "{forbidden_grant}"
    );
    let saved = permission_mcp_call(
        &state,
        &steward,
        "create",
        json!({"path":format!(
            "grants?role={}&member={}&resource={}",
            recipe["role"]["id"].as_str().unwrap(), requester.actor_id,
            recipe["resource"]["id"].as_str().unwrap(),
        )}),
    )
    .await?;
    assert_eq!(
        saved["isError"], false,
        "a discovered project grantor must really delegate: {saved}"
    );
    let proposal = propose(&state, &owner, "steward-grant", "Project approval").await?;
    let current = knowledge(&state, &requester, "knowledge.get", json!({"id":proposal})).await?;
    let accepted = permission_mcp_call(
        &state,
        &requester,
        "update",
        json!({
            "path":format!("knowledge/{proposal}/decision?key=steward-approval&revision={}",
                current["revision"].as_str().unwrap()), "body":"accept",
        }),
    )
    .await?;
    assert_eq!(accepted["isError"], false, "{accepted}");

    let sibling = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Sibling','sibling','sibling-tenant','sibling-project')")
        .bind(sibling).bind(owner.org_id).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(sibling).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
        .bind(Uuid::new_v4()).bind(owner.org_id).bind(sibling).bind(requester.actor_id).execute(&pool).await?;
    for actor in [&owner, &requester] {
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3),($1,$2,$4) ON CONFLICT DO NOTHING")
            .bind(actor.id).bind(owner.org_id).bind(owner.project_id).bind(sibling).execute(&pool).await?;
    }
    let sibling_owner = Grant {
        project_id: sibling,
        ..owner.clone()
    };
    let sibling_proposal =
        propose(&state, &sibling_owner, "sibling-grant", "Sibling approval").await?;
    let sibling_read = permission_mcp_call(
        &state,
        &requester,
        "read",
        json!({"path":format!("projects/{sibling}/knowledge/{sibling_proposal}")}),
    )
    .await?;
    assert_eq!(sibling_read["isError"], false, "{sibling_read}");
    let denied = permission_mcp_call(&state, &requester, "update", json!({
        "path":format!("projects/{sibling}/knowledge/{sibling_proposal}/decision?key=sibling-denied&revision={}",
            sibling_read["structuredContent"]["revision"].as_str().unwrap()), "body":"accept",
    })).await?;
    assert_eq!(
        denied["structuredContent"]["error"]["code"], "forbidden",
        "{denied}"
    );
    let administrator: Uuid =
        sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name='Admin'")
            .bind(owner.org_id)
            .fetch_one(&pool)
            .await?;
    let broader = permission_mcp_call(
        &state,
        &steward,
        "create",
        json!({"path":format!(
            "grants?role={administrator}&member={}&resource={}", requester.actor_id, owner.org_id,
        )}),
    )
    .await?;
    assert_eq!(
        broader["structuredContent"]["error"]["code"], "forbidden",
        "{broader}"
    );
    Ok(())
}

/// Changing `DEFAULT_CONNECTION_PROFILE` fails this: a connection with no saved row is All.
#[test]
fn a_missing_connection_profile_is_all() {
    assert_eq!(super::updates::DEFAULT_CONNECTION_PROFILE, "all");
}

/// An agent connection with no saved row stays All. Slack with no saved row is Balanced, and
/// choosing Slack as where updates go does not raise it to All.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_missing_profiles_default_to_all_for_a_connection_and_balanced_for_slack()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_profile_defaults", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        assert_eq!(
            super::updates::shown_profile(&pool, owner.id).await?,
            "all",
            "a connection with no saved row is All"
        );
        assert_eq!(
            super::updates::effective_slack(&pool, owner.org_id, owner.actor_id).await?,
            "balanced",
            "Slack with no saved row is Balanced"
        );
        super::updates::choose(&pool, owner.org_id, owner.actor_id, "slack").await?;
        assert_eq!(
            super::updates::effective_slack(&pool, owner.org_id, owner.actor_id).await?,
            "balanced",
            "choosing Slack does not raise it to All"
        );
        sqlx::query("DELETE FROM member_notification_profiles WHERE member_id=$1")
            .bind(owner.actor_id)
            .execute(&pool)
            .await?;
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3)")
            .bind(install).bind(owner.org_id).bind(owner.project_id).execute(&pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id,dm_prompts) VALUES($1,$2,'U1',$3,$4,false)")
            .bind(Uuid::new_v4()).bind(install).bind(owner.actor_id).bind(owner.id).execute(&pool).await?;
        assert_eq!(
            super::updates::effective_slack(&pool, owner.org_id, owner.actor_id).await?,
            "none",
            "a link with prompts off and no saved row is Home only"
        );
        Ok(())
    })
    .await
}

#[test]
fn balanced_delivery_sends_a_decision_and_a_message_and_not_progress() {
    let decision =
        json!({"name": "decision.requested", "data": {"change": "requested", "awaited": true}});
    let unawaited_decision =
        json!({"name": "decision.requested", "data": {"change": "requested", "awaited": false}});
    let message = json!({"name": "message.updated", "data": {"change": "received"}});
    let review = json!({"name": "thread.activity", "data": {"change": "review_requested"}});
    let progress = json!({"name": "thread.updated", "data": {"change": "progress"}});
    assert!(super::updates::allows_event("balanced", &decision, None));
    assert!(!super::updates::allows_event(
        "balanced",
        &unawaited_decision,
        None
    ));
    assert!(super::updates::allows_event("balanced", &message, None));
    assert!(super::updates::allows_event("balanced", &review, None));
    assert!(!super::updates::allows_event("balanced", &progress, None));
    assert!(super::updates::allows_event("all", &progress, None));
    assert!(!super::updates::allows_event("none", &message, None));
}

/// A connection whose member never chose a profile keeps every event; only a chosen profile
/// masks. A `balanced` default silently stopped every webhook's progress on 26 Nov 2026.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_connection_without_a_profile_keeps_every_event() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_profile_default", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let progress =
            json!({"name": "thread.updated", "data": {"change": "progress"}}).to_string();
        assert!(super::updates::allows(&pool, owner.id, &progress).await?);
        // A grant with no connection row is not filtered: the sweep already authorized it.
        assert!(super::updates::allows(&pool, Uuid::new_v4(), &progress).await?);
        let mut conn = pool.acquire().await?;
        super::updates::save_profile(
            &mut conn,
            owner.org_id,
            owner.actor_id,
            &owner.id.to_string(),
            "balanced",
        )
        .await?;
        assert!(!super::updates::allows(&pool, owner.id, &progress).await?);
        Ok(())
    })
    .await
}

/// A failing or sleeping Chief workspace must not stall `events::sweep`, freeze
/// `observed_through`, or bump `team_workspaces.last_activity_at` / wake a suspended workspace.
/// Discovery sweeps read Studio's stored transcript (`transcripts::sync_due` owns live copying),
/// while interactive `chief.get` (`ReadMode::Live`) still consults the active harness.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_discovery_sweep_reads_stored_history_without_harness_or_waking_workspace()
-> anyhow::Result<()> {
    use axum::{Router, http::StatusCode};
    use std::sync::atomic::{AtomicUsize, Ordering};

    studio_db::test_util::isolated("mcp_discovery_sweep_stored", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let sender = Sender::loopback();
        let owner = member(&state, "Owner").await?;
        let (_, invocation) = work(&pool, &owner).await?;
        let _identity = crate::identity_fixture::Fixture::start().await?;

        // Mock an active workspace harness that always fails with HTTP 503 ("Agent history could
        // not be read." on a Freshness::Required read).
        let hits = Arc::new(AtomicUsize::new(0));
        let observed = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let runtime = format!("http://{}/sandboxes/sandbox/", listener.local_addr()?);
        let app = Router::new().fallback(move || {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                StatusCode::SERVICE_UNAVAILABLE
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        // SAFETY: database smokes run one at a time.
        unsafe {
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
            std::env::set_var(
                "STUDIO_BACKEND_CREDENTIALS_JSON",
                json!({"project-events":{"organizationId":owner.org_id,"tenantId":"tenant-events"}})
                    .to_string(),
            );
        }

        // Attach an active session and an active routed workspace whose last_activity_at is 30m old.
        let binding = Uuid::new_v4();
        let before_activity: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "INSERT INTO team_workspaces(project_id,org_id,phase,generation,last_activity_at) \
             VALUES($1,$2,'active',1,now()-interval '30 minutes') \
             ON CONFLICT (project_id) DO UPDATE SET phase='active',generation=1,last_activity_at=now()-interval '30 minutes' \
             RETURNING last_activity_at",
        )
        .bind(owner.project_id)
        .bind(owner.org_id)
        .fetch_one(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) \
             VALUES($1,$2,1,'sandbox','sandbox',$3)",
        )
        .bind(binding)
        .bind(owner.project_id)
        .bind(&runtime)
        .execute(&pool)
        .await?;
        sqlx::query(
            "UPDATE agent_conversations \
             SET application_id='system-agent', harness_session_id='sess-1', \
                 execution_tenant='tenant-events', execution_project='project-events', \
                 runtime_url=$2, application_revision='fixture' \
             WHERE id=$1",
        )
        .bind(invocation)
        .bind(&runtime)
        .execute(&pool)
        .await?;
        sqlx::query(
            "UPDATE conversation_sessions SET harness_session_id='sess-1', state='active', route_binding=$2 \
             WHERE conversation_id=$1 AND generation=1",
        )
        .bind(invocation)
        .bind(binding)
        .execute(&pool)
        .await?;

        let owner_state = scoped(&state, &owner);
        let (url, callback) = listen(true).await;
        let sub = subscribe(
            &owner_state,
            &owner,
            &params(DISCOVERY_UPDATED, json!({}), &url, &secret()),
            &sender,
        )
        .await?;
        let sub_id = sub["id"].as_str().unwrap().to_owned();

        // Pin observed_through in the past so we can verify the sweep advances it.
        let old_cursor: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "UPDATE mcp_event_subscriptions SET observed_through=now()-interval '1 minute' \
             WHERE id=$1 RETURNING observed_through",
        )
        .bind(&sub_id)
        .fetch_one(&pool)
        .await?;

        // Seed stored transcript events (as `transcripts::sync_due` writes them) and run sweep.
        transcript(
            &pool,
            invocation,
            &[
                json!({"type":"message.received","data":{"message":"Status?"}}),
                json!({"type":"message.completed","data":{"message":"All clear."}}),
                json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
            ],
        )
        .await?;
        sweep_and_settle(&state).await?;

        // 1. The sweep delivered the genuine `discovery.updated` completion event.
        let seen = received(&callback, 1).await;
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].1["name"], DISCOVERY_UPDATED);
        assert_eq!(seen[0].1["data"]["change"], "completed");
        assert_eq!(seen[0].1["data"]["result"], json!({"text": "All clear."}));

        // 2. The sweep made ZERO HTTP calls to the failing harness.
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "events::sweep must not contact the harness for Discovery status reads"
        );

        // 3. `observed_through` advanced instead of freezing.
        let new_cursor: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT observed_through FROM mcp_event_subscriptions WHERE id=$1",
        )
        .bind(&sub_id)
        .fetch_one(&pool)
        .await?;
        assert!(
            new_cursor > old_cursor,
            "observed_through must advance: old={old_cursor} new={new_cursor}"
        );

        // 4. `team_workspaces.last_activity_at` was NOT bumped by the sweep.
        let after_activity: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT last_activity_at FROM team_workspaces WHERE project_id=$1")
                .bind(owner.project_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            after_activity, before_activity,
            "events::sweep must not bump workspace last_activity_at"
        );

        // 5. A suspended workspace is NOT woken by a Discovery sweep.
        sqlx::query(
            "UPDATE team_workspaces SET phase='suspended', wake_requested_at=NULL WHERE project_id=$1",
        )
        .bind(owner.project_id)
        .execute(&pool)
        .await?;
        sqlx::query(
            "UPDATE mcp_event_subscriptions SET observed_through=now()-interval '1 minute' WHERE id=$1",
        )
        .bind(&sub_id)
        .execute(&pool)
        .await?;
        sweep_and_settle(&state).await?;
        let wake_requested: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT wake_requested_at FROM team_workspaces WHERE project_id=$1")
                .bind(owner.project_id)
                .fetch_one(&pool)
                .await?;
        assert!(
            wake_requested.is_none(),
            "events::sweep must not request waking a suspended workspace: {wake_requested:?}"
        );

        // 6. Interactive `chief.get` (ReadMode::Live) still consults the active harness.
        sqlx::query("UPDATE team_workspaces SET phase='active' WHERE project_id=$1")
            .bind(owner.project_id)
            .execute(&pool)
            .await?;
        let live = crate::integrations::external_agents::execute(
            &owner_state,
            &owner,
            "chief.get",
            &json!({"invocationId": invocation}),
        )
        .await;
        assert!(
            matches!(&live, Err(AppError::Unavailable(msg)) if msg == "Agent history could not be read."),
            "interactive chief.get must still consult the active harness: {live:?}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "interactive chief.get should hit the active harness once"
        );

        server.abort();
        Ok(())
    })
    .await
}

/// Project-wide `thread.updated` source-change steps are scoped by stake (with one first
/// `submitted` notice for project approvers, excluding own raises) and deduplicated against
/// `thread.activity`; single-thread subscriptions and Slack chat/bridge deliveries are
/// unaffected, and suppressed events still advance stored observations and cursors so nothing
/// replays.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_source_step_scoping_dedup_bridge_and_no_replay() -> anyhow::Result<()> {
    studio_db::test_util::isolated("source_step_scoping", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let requester = member(&state, "Requester").await?;
        let approver = super::roleplay_eval::teammate(&state, &requester, "Approver").await?;
        let follower_act =
            super::roleplay_eval::teammate(&state, &requester, "FollowerAct").await?;
        let follower_no_act =
            super::roleplay_eval::teammate(&state, &requester, "FollowerNoAct").await?;
        let unrelated = super::roleplay_eval::teammate(&state, &requester, "Unrelated").await?;

        let thread_id: Uuid = crate::workspace::create_thread_as(
            &state,
            requester.actor_id,
            crate::workspace::CreateThread {
                org_id: requester.org_id,
                project_id: Some(requester.project_id),
                idea: "Scope webhook source steps".into(),
                operation_id: "start-scope-test".into(),
                attachment_ids: Vec::new(),
            },
        )
        .await?["id"]
            .as_str()
            .unwrap()
            .parse()?;

        let (url, cb) = listen(true).await;
        let sec = secret();

        let add_sub = |grant_id: Uuid, event: &str, arguments: Value, origin: &str| {
            let pool = pool.clone();
            let sub_id = format!("sub_{}", Uuid::new_v4().simple());
            let event = event.to_owned();
            let url = url.clone();
            let sec = sec.clone();
            let origin = origin.to_owned();
            async move {
                let inserted = store::upsert(
                    &pool,
                    store::New {
                        id: &sub_id,
                        grant_id,
                        event: &event,
                        arguments: &arguments,
                        url: &url,
                        secret: &sec,
                        expires_at: None,
                        seen: &store::Seen::default(),
                        origin: &origin,
                        batch: false,
                    },
                )
                .await?;
                assert!(inserted);
                let live = store::live(&pool).await?.1;
                Ok::<store::Subscription, anyhow::Error>(
                    live.into_iter().find(|s| s.id == sub_id).unwrap(),
                )
            }
        };

        // Subscriptions: requester, approver, and follower_act hold both thread.updated & thread.activity.
        // follower_no_act and unrelated hold thread.updated only.
        // single_thread holds a single-thread subscription (only=true) for unrelated.
        // chat_sub holds a chat-origin subscription for unrelated.
        let req_sub = add_sub(requester.id, THREAD_UPDATED, json!({}), "studio").await?;
        add_sub(requester.id, THREAD_ACTIVITY, json!({}), "studio").await?;
        let app_sub = add_sub(approver.id, THREAD_UPDATED, json!({}), "studio").await?;
        add_sub(approver.id, THREAD_ACTIVITY, json!({}), "studio").await?;
        let fact_sub = add_sub(follower_act.id, THREAD_UPDATED, json!({}), "studio").await?;
        add_sub(follower_act.id, THREAD_ACTIVITY, json!({}), "studio").await?;
        // `client` origin does not auto-backfill `thread.activity` (unlike `studio`), so
        // `follower_no_act` holds `thread.updated` only.
        let fno_sub = add_sub(follower_no_act.id, THREAD_UPDATED, json!({}), "client").await?;
        let unr_sub = add_sub(unrelated.id, THREAD_UPDATED, json!({}), "studio").await?;
        let only_sub = add_sub(
            unrelated.id,
            THREAD_UPDATED,
            json!({"threadId": thread_id}),
            "client",
        )
        .await?;
        let chat_sub = add_sub(unrelated.id, THREAD_UPDATED, json!({}), super::chat::ORIGIN).await?;

        // Subscribe requester, follower_act, and follower_no_act to the thread BEFORE recording activity.
        {
            let mut conn = pool.acquire().await?;
            crate::thread_conversation::subscribe(
                &mut conn,
                requester.org_id,
                thread_id,
                &[
                    requester.actor_id,
                    follower_act.actor_id,
                    follower_no_act.actor_id,
                ],
                crate::thread_conversation::Reason::Subscribed,
            )
            .await?;
            sqlx::query(
                "UPDATE thread_subscriptions SET updated_at = now() - interval '5 minutes' WHERE thread_id = $1",
            )
            .bind(thread_id)
            .execute(&mut *conn)
            .await?;
            // Record matching thread_activity entries for submission:1 (raised at head1 and merged).
            crate::thread_conversation::record(
                &mut conn,
                crate::thread_conversation::Entry {
                    org: requester.org_id,
                    project: Some(requester.project_id),
                    thread: Some(thread_id),
                    actor: Some(requester.actor_id),
                    kind: "change",
                    subject: Some(crate::thread_conversation::Subject::Change("submission:1")),
                    addressed: Vec::new(),
                    body: None,
                    data: json!({"state": "raised", "headSha": "head1", "title": "Scope change"}),
                    operation: "test-raised-1".into(),
                },
            )
            .await?;
            crate::thread_conversation::record(
                &mut conn,
                crate::thread_conversation::Entry {
                    org: requester.org_id,
                    project: Some(requester.project_id),
                    thread: Some(thread_id),
                    actor: Some(requester.actor_id),
                    kind: "change",
                    subject: Some(crate::thread_conversation::Subject::Change("submission:1")),
                    addressed: Vec::new(),
                    body: None,
                    data: json!({"state": "merged", "headSha": "head1", "title": "Scope change"}),
                    operation: "test-merged-1".into(),
                },
            )
            .await?;
        }

        let make_outgoing = |sub: &store::Subscription,
                             change: &str,
                             source_change: Value,
                             first_submitted: bool|
         -> super::sweep::Outgoing {
            let body = json!({
                "eventId": format!("evt_{}_{change}", sub.id),
                "name": THREAD_UPDATED,
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "data": {
                    "threadId": thread_id,
                    "change": change,
                    "state": "completed",
                    "sourceChange": source_change,
                },
                "cursor": null,
            })
            .to_string();
            super::sweep::Outgoing {
                subscription: sub.clone(),
                id: format!("evt_{}_{change}", sub.id),
                body,
                first_submitted,
            }
        };

        let submitted_head1 = json!({
            "id": "submission:1",
            "state": "pending",
            "headSha": "head1",
            "requestedById": requester.actor_id,
            "canApprove": true,
        });
        let submitted_head1_non_approver = json!({
            "id": "submission:1",
            "state": "pending",
            "headSha": "head1",
            "requestedById": requester.actor_id,
            "canApprove": false,
        });
        let submitted_reviewer = json!({
            "id": "submission:1",
            "state": "pending",
            "headSha": "head1",
            "requestedById": requester.actor_id,
            "canApprove": false,
            "forReviewer": true,
        });
        let merged_our_git = json!({
            "id": "submission:1",
            "state": "merged",
            "headSha": "head1",
            "requestedById": requester.actor_id,
            "canApprove": true,
        });
        let merged_github = json!({
            "id": "github:9:42",
            "state": "merged",
            "requestedById": requester.actor_id,
            "canApprove": false,
        });

        // 1. First submitted: approver (non-follower) hears ONCE; repeat head suppressed; own raise suppressed.
        assert!(
            super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&app_sub, "submitted", submitted_head1.clone(), true)
            )
            .await?,
            "approver should hear first submitted on a newly raised change"
        );
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&app_sub, "submitted", submitted_head1.clone(), false)
            )
            .await?,
            "approver without stake must not hear repeat head push"
        );
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&req_sub, "submitted", submitted_head1.clone(), true)
            )
            .await?,
            "own submitted raise must be suppressed"
        );
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(
                    &unr_sub,
                    "submitted",
                    submitted_head1_non_approver.clone(),
                    true
                )
            )
            .await?,
            "unrelated non-approver must not hear submitted"
        );

        // 2. R2 dedup on submitted & merged: with vs without thread.activity subscription.
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(
                    &fact_sub,
                    "submitted",
                    submitted_head1_non_approver.clone(),
                    true
                )
            )
            .await?,
            "follower with thread.activity drops duplicate submitted"
        );
        assert!(
            super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&fact_sub, "submitted", submitted_reviewer.clone(), true)
            )
            .await?,
            "named reviewer still hears submitted immediately"
        );
        assert!(
            super::sweep::source_step_allows(
                &pool,
                &make_outgoing(
                    &fno_sub,
                    "submitted",
                    submitted_head1_non_approver.clone(),
                    true
                )
            )
            .await?,
            "follower without thread.activity keeps submitted"
        );
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&fact_sub, "merged", merged_our_git.clone(), false)
            )
            .await?,
            "follower with thread.activity drops duplicate merged"
        );
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&req_sub, "merged", merged_our_git.clone(), false)
            )
            .await?,
            "requester with thread.activity drops duplicate merged (hears own merge via thread.activity)"
        );
        assert!(
            super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&fno_sub, "merged", merged_our_git.clone(), false)
            )
            .await?,
            "follower without thread.activity keeps merged"
        );
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&app_sub, "merged", merged_our_git.clone(), false)
            )
            .await?,
            "non-follower approver has no stake on merged"
        );
        // Finding 5 safety: a merge with no thread_activity row (e.g. GitHub PR) is NOT dropped.
        assert!(
            super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&fact_sub, "merged", merged_github.clone(), false)
            )
            .await?,
            "merge without thread_activity entry must not be dropped"
        );

        // 3. Approved & held stay for stake-holders, suppressed for non-stake.
        assert!(
            super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&fact_sub, "approved", submitted_head1.clone(), false)
            )
            .await?
        );
        assert!(
            !super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&app_sub, "approved", submitted_head1.clone(), false)
            )
            .await?
        );
        assert!(
            super::sweep::source_step_allows(
                &pool,
                &make_outgoing(&req_sub, "held", submitted_head1.clone(), false)
            )
            .await?
        );

        // 4. Single-thread subscription (`only`) keeps every step.
        for change in ["submitted", "approved", "merged", "held"] {
            assert!(
                super::sweep::source_step_allows(
                    &pool,
                    &make_outgoing(&only_sub, change, submitted_head1_non_approver.clone(), false)
                )
                .await?,
                "single-thread subscription must keep {change}"
            );
        }

        // 5. End-to-end deliver_and_commit: suppressed event sends 0 HTTP requests AND still
        // commits its observation row and advances observed_through so nothing replays.
        let new_cursor = chrono::Utc::now() + chrono::Duration::seconds(5);
        let obs_key = r#"{"state":"completed","source":"pending:head1","seen_submissions":["submission:1"]}"#;
        let sender = Sender::for_config(&state.config);
        super::sweep::deliver_and_commit(
            &state,
            &sender,
            vec![super::sweep::SubscriptionSweep {
                subscription_id: unr_sub.id.clone(),
                deliveries: vec![super::sweep::PendingDelivery {
                    subscription_id: unr_sub.id.clone(),
                    observations: vec![(thread_id, obs_key.to_owned())],
                    events: vec![make_outgoing(
                        &unr_sub,
                        "submitted",
                        submitted_head1_non_approver.clone(),
                        true,
                    )],
                }],
                observed_through: Some(new_cursor),
            }],
        )
        .await;
        assert!(
            cb.seen.lock().unwrap().is_empty(),
            "suppressed event must not hit webhook receiver"
        );
        let stored_key: Option<String> = sqlx::query_scalar(
            "SELECT state_key FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
        )
        .bind(&unr_sub.id)
        .bind(thread_id)
        .fetch_optional(&pool)
        .await?;
        assert_eq!(
            stored_key.as_deref(),
            Some(obs_key),
            "suppressed event must still commit its observation key"
        );
        let advanced: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT observed_through FROM mcp_event_subscriptions WHERE id=$1",
        )
        .bind(&unr_sub.id)
        .fetch_one(&pool)
        .await?;
        assert!(
            advanced >= new_cursor - chrono::Duration::milliseconds(1),
            "suppressed event must still advance observed_through cursor"
        );

        // 6. Slack chat origin subscription takes the chat::prompts::record branch before the
        // webhook source-step filter (and post_bridge_event runs before both), advancing its
        // observation and cursor without touching the webhook receiver.
        let chat_event = make_outgoing(
            &chat_sub,
            "submitted",
            submitted_head1_non_approver.clone(),
            false,
        );
        super::sweep::deliver_and_commit(
            &state,
            &sender,
            vec![super::sweep::SubscriptionSweep {
                subscription_id: chat_sub.id.clone(),
                deliveries: vec![super::sweep::PendingDelivery {
                    subscription_id: chat_sub.id.clone(),
                    observations: vec![(thread_id, obs_key.to_owned())],
                    events: vec![chat_event],
                }],
                observed_through: Some(new_cursor),
            }],
        )
        .await;
        let chat_obs: Option<String> = sqlx::query_scalar(
            "SELECT state_key FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
        )
        .bind(&chat_sub.id)
        .bind(thread_id)
        .fetch_optional(&pool)
        .await?;
        assert_eq!(
            chat_obs.as_deref(),
            Some(obs_key),
            "chat-origin subscription must complete its own branch and commit observations"
        );

        Ok(())
    })
    .await
}

/// Standalone webhooks (`client_id = "webhook"`):
/// - 0-project org returns HTTP 400 (`AppError::Invalid`) without touching `agent_connections`.
/// - Test-first failure leaves 0 rows in `agent_connections`.
/// - Two webhooks on the same host (`127.0.0.1`) both appear in `updates::state()` without collapsing.
/// - Per-webhook test fires ONLY that webhook.
/// - `PUT .../webhook` with omitted `url` preserves sealed secret + auth header (re-sealed under new AAD) and updates events & label.
/// - `sweep` auto-renews active standalone webhooks with studio subscriptions + active org membership.
/// - `DELETE .../webhook` removes studio subscriptions AND revokes the standalone connection.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_standalone_webhooks_end_to_end() -> anyhow::Result<()> {
    studio_db::test_util::isolated("standalone_webhooks_e2e", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let sender = Sender::loopback();

        // 1. User in an org with 0 active projects gets HTTP 400 (AppError::Invalid) and 0 DB rows.
        let empty_user_id = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'NoProj',$2)")
            .bind(empty_user_id)
            .bind(format!("{empty_user_id}@example.test"))
            .execute(&pool)
            .await?;
        let empty_org = state.authz.bootstrap_org(empty_user_id).await?;
        let empty_user = crate::auth::CurrentUser {
            user_id: empty_user_id,
            session_id: Uuid::new_v4(),
        };
        let (ok_url_1, cb_1) = listen(false).await;
        let err = settings::create_standalone_with(
            &state,
            &empty_user,
            empty_org,
            settings::CreateStandaloneWebhook {
                label: Some("Empty Org Hook".into()),
                url: ok_url_1.clone(),
                authorization: None,
                events: None,
                batch: None,
                project_ids: None,
            },
            &sender,
        )
        .await
        .expect_err("0-project org must fail");
        assert!(matches!(err, AppError::Invalid(_)), "expected Invalid, got {err:?}");
        let empty_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agent_connections WHERE actor_id=$1",
        )
        .bind(empty_user_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(empty_rows, 0, "0-project failure must leave 0 connection rows");
        assert!(cb_1.seen.lock().unwrap().is_empty(), "must fail before sending test");

        // 2. Member with an active project (no MCP connections at all!).
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Standalone',$2)")
            .bind(actor)
            .bind(format!("{actor}@example.test"))
            .execute(&pool)
            .await?;
        let org = state.authz.bootstrap_org(actor).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Main','main')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
            .bind(project)
            .bind(org)
            .bind(actor)
            .execute(&pool)
            .await?;
        let user = crate::auth::CurrentUser {
            user_id: actor,
            session_id: Uuid::new_v4(),
        };

        // 3. Test-first failure: receiver returns 400 -> leaves 0 rows in agent_connections.
        let (fail_url, fail_cb) = listen(false).await;
        fail_cb.statuses.lock().unwrap().push(400);
        let fail_err = settings::create_standalone_with(
            &state,
            &user,
            org,
            settings::CreateStandaloneWebhook {
                label: Some("Bad Hook".into()),
                url: fail_url,
                authorization: None,
                events: None,
                batch: None,
                project_ids: None,
            },
            &sender,
        )
        .await
        .expect_err("400 test response must fail creation");
        assert!(matches!(fail_err, AppError::Invalid(_)), "expected Invalid, got {fail_err:?}");
        let rows_after_fail: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agent_connections WHERE actor_id=$1",
        )
        .bind(actor)
        .fetch_one(&pool)
        .await?;
        assert_eq!(rows_after_fail, 0, "failed test-first create must leave 0 rows in agent_connections");

        // 4. Create 2 standalone webhooks on the SAME host (127.0.0.1).
        let (ok_url_2, cb_2) = listen(false).await;
        let created_1 = settings::create_standalone_with(
            &state,
            &user,
            org,
            settings::CreateStandaloneWebhook {
                label: Some("Claude Code".into()),
                url: ok_url_1.clone(),
                authorization: Some("Bearer claude-token".into()),
                events: Some(vec![THREAD_UPDATED.into()]),
                batch: None,
                project_ids: None,
            },
            &sender,
        )
        .await?;
        let created_2 = settings::create_standalone_with(
            &state,
            &user,
            org,
            settings::CreateStandaloneWebhook {
                label: Some("Orca".into()),
                url: ok_url_2.clone(),
                authorization: Some("Bearer orca-secret".into()),
                events: Some(vec![THREAD_UPDATED.into(), DECISION_REQUESTED.into()]),
                batch: None,
                project_ids: None,
            },
            &sender,
        )
        .await?;
        let id_1 = Uuid::parse_str(created_1["connectionId"].as_str().unwrap())?;
        let id_2 = Uuid::parse_str(created_2["connectionId"].as_str().unwrap())?;
        assert_eq!(created_1["label"], "Claude Code");
        assert_eq!(created_1["standalone"], true);
        assert_eq!(created_2["label"], "Orca");
        assert_eq!(created_2["standalone"], true);

        // Both webhooks appear in updates::state() without collapsing despite same host (127.0.0.1).
        let upd = updates::state(&pool, org, actor).await?;
        let dests = upd["destinations"].as_array().unwrap();
        assert_eq!(dests.len(), 2, "distinct webhooks on same host must not collapse: {upd}");
        let labels: Vec<&str> = dests.iter().map(|d| d["label"].as_str().unwrap()).collect();
        assert!(labels.contains(&"Claude Code") && labels.contains(&"Orca"), "{upd}");
        assert!(dests.iter().all(|d| d["standalone"] == true && d["events"].is_array()), "{upd}");

        // Standalone webhook is included in team_messages delivery reach.
        let grant_1 = agent_access::home_grant(&state, id_1).await?;
        let reach = crate::team_messages::message_delivery(&pool, &grant_1).await?;
        assert_eq!(reach["member"], "receiving", "{reach}");
        assert_eq!(reach["connection"], "receiving", "{reach}");

        // 5. Per-webhook test fires ONLY webhook #1 (webhook #2 gets 0 new requests).
        let before_1 = cb_1.seen.lock().unwrap().len();
        let before_2 = cb_2.seen.lock().unwrap().len();
        let test_res = settings::test_connection_with(&state, &grant_1, &sender).await?;
        assert_eq!(test_res["delivered"], true, "{test_res}");
        assert_eq!(test_res["connectionId"], id_1.to_string());
        assert_eq!(cb_1.seen.lock().unwrap().len(), before_1 + 1);
        assert_eq!(cb_2.seen.lock().unwrap().len(), before_2, "per-webhook test must not blast webhook #2");

        // 6. PUT .../webhook with omitted URL updates events & label while preserving sealed auth & secret.
        let grant_2 = agent_access::home_grant(&state, id_2).await?;
        settings::configure(
            &state,
            &grant_2,
            settings::Webhook {
                url: None,
                authorization: None,
                clear_authorization: false,
                label: Some("Orca Alerts".into()),
                events: vec![DISCOVERY_UPDATED.into()],
                batch: None,
            },
            &sender,
        )
        .await?;
        let upd_after_edit = updates::state(&pool, org, actor).await?;
        let edited = upd_after_edit["destinations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["connectionId"] == id_2.to_string())
            .expect("edited webhook present");
        assert_eq!(edited["label"], "Orca Alerts");
        let edited_events: Vec<&str> = edited["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(edited_events.contains(&DISCOVERY_UPDATED));
        assert!(!edited_events.contains(&THREAD_UPDATED));
        // Prove re-sealed credentials under new subscription AAD still open & deliver with original auth header.
        let test_2 = settings::test_connection_with(&state, &grant_2, &sender).await?;
        assert_eq!(test_2["delivered"], true, "{test_2}");
        let last_headers = cb_2.seen.lock().unwrap().last().unwrap().0.clone();
        assert_eq!(
            last_headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer orca-secret"),
            "preserved authorization header must be re-sealed and sent"
        );

        // 7. Scoped auto-renewal in sweep: expires_at < now()+15d with studio sub + active membership renews.
        sqlx::query("UPDATE agent_connections SET expires_at = now() + interval '5 days' WHERE id=$1")
            .bind(id_1)
            .execute(&pool)
            .await?;
        let orphan_grant = agent_access::create_internal(
            &state,
            actor,
            project,
            agent_access::WEBHOOK_CLIENT,
            "Orphan",
        )
        .await?;
        sqlx::query("UPDATE agent_connections SET expires_at = now() + interval '5 days' WHERE id=$1")
            .bind(orphan_grant.id)
            .execute(&pool)
            .await?;
        sweep::sweep(&state, &sender).await?;
        let renewed_1: bool = sqlx::query_scalar(
            "SELECT expires_at > now() + interval '20 days' FROM agent_connections WHERE id=$1",
        )
        .bind(id_1)
        .fetch_one(&pool)
        .await?;
        let renewed_orphan: bool = sqlx::query_scalar(
            "SELECT expires_at > now() + interval '20 days' FROM agent_connections WHERE id=$1",
        )
        .bind(orphan_grant.id)
        .fetch_one(&pool)
        .await?;
        assert!(renewed_1, "active standalone webhook with studio sub must auto-renew");
        assert!(!renewed_orphan, "standalone webhook without studio sub must NOT auto-renew");

        // 8. DELETE .../webhook on standalone WEBHOOK_CLIENT removes subscriptions AND revokes connection.
        let status = settings::remove(
            axum::extract::State(state.clone()),
            user,
            axum::extract::Path(id_1),
        )
        .await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let subs_left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1",
        )
        .bind(id_1)
        .fetch_one(&pool)
        .await?;
        let revoked: bool = sqlx::query_scalar(
            "SELECT revoked_at IS NOT NULL AND token_hash IS NULL FROM agent_connections WHERE id=$1",
        )
        .bind(id_1)
        .fetch_one(&pool)
        .await?;
        assert_eq!(subs_left, 0, "delete must remove all studio subscriptions");
        assert!(revoked, "delete on standalone webhook must revoke connection");

        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and knowledge storage"]
async fn postgres_decision_build_routes_one_brief_to_the_deciders_receiver() -> anyhow::Result<()> {
    use crate::knowledge_files::{acceptance, build};
    studio_db::test_util::isolated("decision_local_build", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (owner, editor) = decider_and_editor(&state).await?;
        let created = crate::workspace::create_thread_in_context(
            &state,
            owner.actor_id,
            crate::workspace::CreateThread {
                org_id: owner.org_id,
                project_id: Some(owner.project_id),
                idea: "Record project handoffs".into(),
                operation_id: "local-build-thread".into(),
                attachment_ids: vec![],
            },
            Some(owner.project_id),
        )
        .await?;
        let thread: Uuid = serde_json::from_value(created["id"].clone())?;
        let doc = propose(&state, &editor, "local-build", "Record handoffs").await?;
        let attached = knowledge(
            &state,
            &owner,
            "knowledge.attach",
            json!({"threadId":thread,"documentId":doc}),
        )
        .await?;
        let request = || build::Request {
            thread_id: thread,
            destination: build::Destination::Local,
        };
        let decision = || acceptance::Decide {
            file_id: doc,
            revision: serde_json::from_value(attached["revision"].clone()).unwrap(),
            action: "accept".into(),
            rationale: String::new(),
        };
        let accept = || {
            build::accept(
                &state,
                &owner,
                "build-once",
                decision(),
                acceptance::Channel::Studio,
                request(),
            )
        };
        assert!(matches!(accept().await, Err(crate::error::AppError::Invalid(message)) if message == build::DISCONNECTED));
        let reviewer = reviewer(&state, &owner).await?;
        assert!(build::choices(&state, reviewer.actor_id, owner.org_id, owner.project_id, thread)
            .await?.is_null());
        let cloud = build::Request { thread_id: thread, destination: build::Destination::Cloud };
        assert!(build::accept(&state, &reviewer, "denied-spend", decision(), acceptance::Channel::Studio, cloud)
            .await.is_err());
        assert!(
            build::accept(
                &state,
                &editor,
                "denied",
                decision(),
                acceptance::Channel::Studio,
                request()
            )
            .await
            .is_err()
        );
        let (url, callback) = listen(true).await;
        settings::configure(
            &state,
            &owner,
            settings::Webhook {
                url: Some(url),
                authorization: None,
                clear_authorization: false,
                label: None,
                events: vec![THREAD_ACTIVITY.into()],
                batch: Some(false),
            },
            &Sender::loopback(),
        )
        .await?;
        assert_eq!(
            build::choices(
                &state,
                owner.actor_id,
                owner.org_id,
                owner.project_id,
                thread
            )
            .await?["local"],
            true
        );
        assert_eq!(
            accept().await?["buildStatus"],
            "Build queued for your local agent."
        );
        assert_eq!(accept().await?["replayed"], true);
        for _ in 0..2 {
            sweep::sweep(&state, &Sender::loopback()).await?;
        }
        let seen = received(&callback, 1).await;
        let briefs: Vec<_> = seen
            .iter()
            .filter(|(_, body, _)| body["data"]["data"]["via"] == "decision")
            .collect();
        assert_eq!(briefs.len(), 1, "{seen:?}");
        let data = &briefs[0].1["data"];
        assert_eq!(data["yours"], true);
        assert_eq!(data["threadId"], thread.to_string());
        assert!(data["body"].as_str().unwrap().contains("Implement the decision"));
        assert_eq!(data["data"]["documentId"], doc.to_string());
        assert!(data["data"]["revision"].is_string());
        assert!(data["data"]["buildReceiver"].is_null());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM team_work WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&pool)
                .await?,
            0
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn postgres_chief_handoff_reaches_the_members_own_local_agent_once() -> anyhow::Result<()> {
    use crate::thread_conversation::local_handoff;
    studio_db::test_util::isolated("chief_local_handoff", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (owner, _editor) = decider_and_editor(&state).await?;
        let created = crate::workspace::create_thread_in_context(
            &state,
            owner.actor_id,
            crate::workspace::CreateThread {
                org_id: owner.org_id,
                project_id: Some(owner.project_id),
                idea: "Build the handoff locally".into(),
                operation_id: "chief-handoff-thread".into(),
                attachment_ids: vec![],
            },
            Some(owner.project_id),
        )
        .await?;
        let thread: Uuid = serde_json::from_value(created["id"].clone())?;
        let context = crate::intelligence::ExecutionContext {
            organization_id: owner.org_id,
            actor_id: owner.actor_id,
            initiating_actor_id: owner.actor_id,
            conversation_id: Some(Uuid::new_v4()),
            audience: vec![owner.actor_id],
            project_id: Some(owner.project_id),
            resource_id: None,
            policy_revision: 0,
            external_grant_id: None,
            capabilities: vec!["threads.handoff".into()],
        };
        let args = json!({"threadId": thread, "operationId": "hand-1", "note": "Use my usual checkout."});
        let entries = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND data->>'via'='local_handoff'",
            )
            .bind(thread)
            .fetch_one(&pool)
            .await
        };

        // No local agent listens: nothing is recorded, and Chief gets the one step to connect.
        let none = local_handoff::native(&state, &context, &args).await?;
        assert_eq!(none["handedOff"], false, "{none}");
        assert_eq!(none["reason"], "no_local_agent");
        assert!(none["connect"].as_str().unwrap().ends_with("/#settings/agents"));
        assert_eq!(entries().await?, 0);

        // Only the member speaking in their own conversation can hand off.
        let mut relayed = context.clone();
        relayed.initiating_actor_id = Uuid::new_v4();
        assert!(matches!(
            local_handoff::native(&state, &relayed, &args).await,
            Err(crate::error::AppError::Forbidden)
        ));

        let (url, callback) = listen(true).await;
        settings::configure(
            &state,
            &owner,
            settings::Webhook {
                url: Some(url),
                authorization: None,
                clear_authorization: false,
                label: None,
                events: vec![THREAD_ACTIVITY.into()],
                batch: Some(false),
            },
            &Sender::loopback(),
        )
        .await?;
        let sent = local_handoff::native(&state, &context, &args).await?;
        assert_eq!(sent["handedOff"], true, "{sent}");
        assert_eq!(sent["deliveryRunning"], false);
        let again = local_handoff::native(&state, &context, &args).await?;
        assert_eq!(again["entryId"], sent["entryId"], "a retry records it once");
        assert_eq!(entries().await?, 1);
        for _ in 0..2 {
            sweep::sweep(&state, &Sender::loopback()).await?;
        }
        let seen = received(&callback, 1).await;
        let briefs: Vec<_> = seen
            .iter()
            .filter(|(_, body, _)| body["data"]["data"]["via"] == "local_handoff")
            .collect();
        assert_eq!(briefs.len(), 1, "{seen:?}");
        let data = &briefs[0].1["data"];
        assert_eq!(data["yours"], true);
        assert_eq!(data["threadId"], thread.to_string());
        let body = data["body"].as_str().unwrap();
        assert!(body.starts_with("Build this thread on my computer"), "{body}");
        assert!(body.ends_with("My note: Use my usual checkout."), "{body}");
        assert!(data["data"]["buildReceiver"].is_null());
        assert_eq!(
            data["respondWith"]["join"]["arguments"]["path"],
            format!("threads/{thread}/participants?key=<key>&repository=<fullName>&branch=<branch>")
        );
        Ok(())
    })
    .await
}
