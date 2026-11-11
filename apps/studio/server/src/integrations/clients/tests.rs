use super::json_response;
use axum::{Json, Router, body::to_bytes, http::StatusCode, response::IntoResponse, routing::get};
use serde_json::{Value, json};

async fn upstream_error(status: StatusCode, body: Value) -> (StatusCode, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/", get(move || async move { (status, Json(body)) })),
        )
        .await
        .unwrap();
    });
    let response = json_response(reqwest::get(format!("http://{address}/")).await)
        .await
        .unwrap_err()
        .into_response();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    server.abort();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn ended_agent_session_has_a_distinct_recovery_response() {
    let (status, body) = upstream_error(
        StatusCode::CONFLICT,
        json!({"code":"session_not_active","error":"private upstream detail"}),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(body["code"], "agent_session_ended");
    assert_eq!(
        body["error"],
        "This conversation has ended. Start a new conversation to continue."
    );
}

#[tokio::test]
async fn unconfirmed_agent_errors_preserve_the_original_operation() {
    for (upstream, code, expected) in [
        (
            StatusCode::CONFLICT,
            "session_not_ready",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            StatusCode::CONFLICT,
            "another_conflict",
            StatusCode::CONFLICT,
        ),
        (
            StatusCode::BAD_GATEWAY,
            "session_not_active",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let (status, body) = upstream_error(upstream, json!({"code":code})).await;
        assert_eq!(status, expected);
        let expected_code = (code == "session_not_ready").then_some("agent_session_starting");
        assert_eq!(body["code"].as_str(), expected_code);
    }
}

#[tokio::test]
async fn an_unpublished_environment_route_is_a_definite_non_delivery() {
    // A restarted lifecycle owner answers this before it republishes the route.
    let (status, body) = upstream_error(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"code":"environment_not_ready"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body["error"],
        "The agent session is starting. Retry with the same operation ID."
    );
    assert_eq!(body["code"], "agent_session_starting");
    assert_eq!(body["retryable"], true);
    // Any other unavailable answer stays uncertain and must be reconciled.
    let (_, body) = upstream_error(StatusCode::SERVICE_UNAVAILABLE, json!({})).await;
    assert_eq!(
        body["error"],
        "Backend operation may be incomplete; reconcile with the same operation ID."
    );
}

#[test]
fn private_signals_credentials_are_confined_to_one_studio_project() {
    use super::*;

    let organization = Uuid::new_v4();
    let project = Uuid::new_v4();
    let local = url::Url::parse("http://127.0.0.1:17315/").unwrap();
    let platform = url::Url::parse("https://signals.example.test/").unwrap();
    let grant = serde_json::from_value(json!({
        "organizationId":organization,
        "tenantId":"tenant",
        "signalsToken":"local-operator",
        "signalsDiagnosisToken":"local-diagnosis",
        "signalsConnection":{
            "studioProjectId":project,
            "url":platform.as_str(),
            "token":"platform-operator"
        }
    }))
    .unwrap();
    let clients = Clients {
        http: reqwest::Client::new(),
        harness: local.clone(),
        horde: None,
        releases: None,
        signals: Some(local.clone()),
        signals_project: None,
        secret: "synthetic-owner-secret-with-at-least-32-bytes".into(),
        principal: system_identity::Principal::new("https://identity.example", "studio").unwrap(),
        audience: "adam-studio".into(),
        credentials: HashMap::from([("repository".to_owned(), grant)]),
        retained_transport: HashMap::new(),
        owner_aliases: Default::default(),
    };
    let clients = clients.within_signals_project(Uuid::new_v4());
    assert_eq!(
        clients
            .signals_connection("repository", "tenant", SignalsAccess::Operator)
            .unwrap(),
        (local, "local-operator")
    );
    let mut clients = clients.within_signals_project(project);
    assert_eq!(
        clients
            .signals_connection("repository", "tenant", SignalsAccess::Operator)
            .unwrap(),
        (platform, "platform-operator")
    );
    for (repository, tenant, access) in [
        ("other-repository", "tenant", SignalsAccess::Operator),
        ("repository", "other-tenant", SignalsAccess::Operator),
        ("repository", "tenant", SignalsAccess::Diagnosis),
    ] {
        assert!(matches!(
            clients.signals_connection(repository, tenant, access),
            Err(AppError::Forbidden)
        ));
    }
    clients
        .credentials
        .get_mut("repository")
        .unwrap()
        .signals_connection
        .as_mut()
        .unwrap()
        .url = "http://untrusted.example.test".into();
    assert!(matches!(
        clients.signals_connection("repository", "tenant", SignalsAccess::Operator),
        Err(AppError::Unavailable(_))
    ));
}

#[test]
fn legacy_dns_transport_retains_original_signed_conversation_identity() {
    use super::*;
    use uuid::Uuid;
    let org = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let id = Uuid::new_v4();
    let legacy = crate::intelligence::runtime_affinity::Profile {
        runtime_url: "http://discover.system.svc.cluster.local:17510/".into(),
        application_id: "system-agent".into(),
        application_revision: "source:old".into(),
        tenant_id: "saved-tenant".into(),
        project_id: "saved-project".into(),
    };
    let canonical = crate::intelligence::runtime_affinity::RuntimeOwner {
        runtime_url: "http://127.0.0.1:17317/".into(),
        application_id: legacy.application_id.clone(),
        application_revision: legacy.application_revision.clone(),
    };
    let aliases = super::super::runtime_owners::Aliases::parse(
        &json!([{"organizationId":org,"profile":legacy,"canonicalOwner":canonical}]).to_string(),
    )
    .unwrap();
    let clients = Clients {
        http: reqwest::Client::new(),
        horde: None,
        releases: None,
        signals: None,
        signals_project: None,
        secret: "synthetic-owner-secret-with-at-least-32-bytes".into(),
        principal: system_identity::Principal::new("https://identity.example", "studio").unwrap(),
        harness: url::Url::parse("http://127.0.0.1:17000/").unwrap(),
        audience: "adam-studio".into(),
        credentials: HashMap::new(),
        retained_transport: HashMap::new(),
        owner_aliases: aliases,
    };
    let mut conversation = super::super::conversations::Conversation {
        id,
        org,
        thread: None,
        project: None,
        application_id: legacy.application_id.clone(),
        application_revision: Some(legacy.application_revision.clone()),
        tenant: legacy.tenant_id.clone(),
        backend_project: legacy.project_id.clone(),
        runtime_url: legacy.runtime_url.clone(),
        session: Some("saved-session".into()),
        native_external_grant: None,
        dream_run: None,
        minion: None,
    };
    for url in [&legacy.runtime_url, &canonical.runtime_url] {
        conversation.runtime_url = url.clone();
        let request = clients
            .conversation_request(
                reqwest::Method::GET,
                &["sessions", "saved-session", "history"],
                &conversation,
                actor,
                None,
            )
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "http://host.docker.internal:17317/sessions/saved-session/history"
        );
        assert_eq!(request.headers()["x-adam-tenant"], "saved-tenant");
        assert_eq!(request.headers()["x-adam-project"], "saved-project");
        let key =
            system_identity::proof::SigningKey::derive(&clients.secret, "system-to-agent").unwrap();
        let claims: Value = system_identity::proof::verify(
            request.headers()["x-studio-assertion"].to_str().unwrap(),
            &key.public_key(),
            &clients.principal,
            "adam-studio",
            chrono::Utc::now().timestamp() as u64,
        )
        .unwrap();
        assert_eq!(claims["organization_id"], org.to_string());
        assert_eq!(claims["conversation_id"], id.to_string());
        assert_eq!(claims["application_revision"], "source:old");
        assert_eq!(claims["tenant_id"], "saved-tenant");
        assert!(claims.get("dream_run").is_none(), "{claims}");
    }
    // A dreaming run's conversation carries its kind in the signed assertion.
    conversation.runtime_url = legacy.runtime_url.clone();
    conversation.dream_run = Some("memory");
    let request = clients
        .conversation_request(
            reqwest::Method::GET,
            &["sessions"],
            &conversation,
            actor,
            None,
        )
        .unwrap()
        .build()
        .unwrap();
    let key =
        system_identity::proof::SigningKey::derive(&clients.secret, "system-to-agent").unwrap();
    let claims: Value = system_identity::proof::verify(
        request.headers()["x-studio-assertion"].to_str().unwrap(),
        &key.public_key(),
        &clients.principal,
        "adam-studio",
        chrono::Utc::now().timestamp() as u64,
    )
    .unwrap();
    assert_eq!(claims["dream_run"], "memory");
    conversation.dream_run = None;
    conversation.runtime_url = legacy.runtime_url.clone();
    conversation.application_revision = Some("source:new".into());
    assert!(
        clients
            .conversation_request(
                reqwest::Method::GET,
                &["sessions"],
                &conversation,
                actor,
                None
            )
            .is_err()
    );
    conversation.application_revision = Some(legacy.application_revision.clone());
    conversation.org = Uuid::new_v4();
    assert!(
        clients
            .conversation_request(
                reqwest::Method::GET,
                &["sessions"],
                &conversation,
                actor,
                None
            )
            .is_err()
    );
    // A team workspace generation accepts only the revision it booted with, so its
    // route's revision is signed whatever the organization's revision has become.
    conversation.application_revision = Some("source:new".into());
    for (booted, signed) in [
        (Some("source:booted"), "source:booted"),
        (None, "source:new"),
    ] {
        let route = crate::team_work::minion::Route {
            binding: Uuid::new_v4(),
            url: "http://127.0.0.1:18820/sandboxes/tw-a/".into(),
            key: "generation-key-with-at-least-32-bytes".into(),
            revision: booted.map(Into::into),
        };
        conversation.minion = Some(route.clone());
        let request = clients
            .conversation_request(
                reqwest::Method::GET,
                &["sessions"],
                &conversation,
                actor,
                None,
            )
            .unwrap()
            .build()
            .unwrap();
        let key =
            system_identity::proof::SigningKey::derive(&route.key, "system-to-agent").unwrap();
        let claims: Value = system_identity::proof::verify(
            request.headers()["x-studio-assertion"].to_str().unwrap(),
            &key.public_key(),
            &clients.principal,
            "adam-studio",
            chrono::Utc::now().timestamp() as u64,
        )
        .unwrap();
        assert_eq!(claims["application_revision"], signed);
    }
}

#[tokio::test]
async fn configured_transports_reuse_connections() {
    use axum::extract::ConnectInfo;
    use std::{
        collections::HashSet,
        net::SocketAddr,
        sync::{Arc, Mutex},
    };

    let peers = Arc::new(Mutex::new(HashSet::new()));
    let observed = peers.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/",
        get(move |ConnectInfo(peer): ConnectInfo<SocketAddr>| {
            let observed = observed.clone();
            async move {
                observed.lock().unwrap().insert(peer);
                "ok"
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    for _ in 0..2 {
        let client = super::HTTP.as_ref().unwrap().clone();
        let response = client
            .get(format!("http://{address}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "ok");
    }
    assert_eq!(
        peers.lock().unwrap().len(),
        1,
        "transport clones must share their keep-alive pool"
    );
    server.abort();
}
