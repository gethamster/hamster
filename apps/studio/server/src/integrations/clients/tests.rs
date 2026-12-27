use super::json_response;
use axum::{Json, Router, body::to_bytes, http::StatusCode, response::IntoResponse, routing::get};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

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
        secret: concat!("synthetic-", "owner-secret-with-at-least-32-bytes").into(),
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
        secret: concat!("synthetic-", "owner-secret-with-at-least-32-bytes").into(),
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
        creator: Uuid::new_v4(),
        thread: None,
        project: None,
        application_id: legacy.application_id.clone(),
        application_revision: Some(legacy.application_revision.clone()),
        tenant: legacy.tenant_id.clone(),
        backend_project: legacy.project_id.clone(),
        runtime_url: legacy.runtime_url.clone(),
        session: Some("saved-session".into()),
        native_external_grant: None,
        reader: false,
        steers: false,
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
            system_identity::proof::SigningKey::derive_p384(&clients.secret, "system-to-agent")
                .unwrap();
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
    let key = system_identity::proof::SigningKey::derive_p384(&clients.secret, "system-to-agent")
        .unwrap();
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
            key: concat!("generation-", "key-with-at-least-32-bytes").into(),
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
            system_identity::proof::SigningKey::derive_p384(&route.key, "system-to-agent").unwrap();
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

fn telemetry_clients(origin: &str, private: bool) -> super::Clients {
    use super::*;
    let project = Uuid::from_u128(1);
    let grant = serde_json::from_value(json!({
        "organizationId":Uuid::from_u128(2), "tenantId":"tenant", "signalsToken":"local-token",
        "signalsDiagnosisToken":"diagnosis-token",
        "signalsConnection":private.then(|| json!({"studioProjectId":project,"url":origin,"token":"operator-token"}))
    })).unwrap();
    Clients {
        http: reqwest::Client::new(),
        harness: url::Url::parse(origin).unwrap(),
        horde: None,
        releases: None,
        signals: Some(url::Url::parse(origin).unwrap()),
        signals_project: Some(project),
        secret: concat!("synthetic-", "secret-with-at-least-32-bytes").into(),
        principal: system_identity::Principal::new("https://identity.example", "studio").unwrap(),
        audience: "adam-studio".into(),
        credentials: HashMap::from([("project".into(), grant)]),
        retained_transport: HashMap::new(),
        owner_aliases: Default::default(),
    }
}

/// The public address and a project's own connection can name one Signals in different ways.
/// Any other address is another Signals, whose tokens the public address would refuse.
#[test]
fn a_project_takes_public_telemetry_only_when_both_addresses_name_one_signals() {
    for (own, same) in [
        ("https://signals.example", true),
        ("https://signals.example/", true),
        ("https://Signals.Example:443/", true),
        ("https://signals.example:8443", false),
        ("https://signals-platform.example", false),
        ("http://signals.default.svc.cluster.local", false),
    ] {
        let mut clients = telemetry_clients(own, true);
        clients.signals = Some(url::Url::parse("https://signals.example").unwrap());
        assert_eq!(
            clients.takes_public_telemetry("project", "tenant").unwrap(),
            same,
            "{own}"
        );
        // Without an address of its own, a project uses the public one.
        let mut shared = telemetry_clients(own, false);
        shared.signals = clients.signals;
        assert!(shared.takes_public_telemetry("project", "tenant").unwrap());
    }
}

/// Clients of an instance whose only entry is its own Signals connection, for `project`.
fn instance_clients(origin: &str, project: Uuid) -> super::Clients {
    let mut clients = telemetry_clients(origin, false).within_signals_project(project);
    let instance = serde_json::from_value(json!({
        "organizationId":Uuid::from_u128(2),"tenantId":"workspace","signalsToken":"instance-token"
    }))
    .unwrap();
    clients.credentials = HashMap::from([(
        studio_core::project_bindings::INSTANCE_SIGNALS.to_owned(),
        instance,
    )]);
    clients
}

#[test]
fn the_instance_connection_serves_only_signals_and_only_for_its_own_project() {
    use super::*;
    let (project, other) = (Uuid::new_v4(), Uuid::new_v4());
    let mut clients = instance_clients("http://127.0.0.1:9/", project);
    let scope = project.to_string();
    let (url, token) = clients
        .signals_connection(&scope, "workspace", SignalsAccess::Operator)
        .unwrap();
    assert_eq!(
        (url.as_str(), token),
        ("http://127.0.0.1:9/", "instance-token")
    );
    assert!(clients.signals_read_enabled(&scope, "workspace").unwrap());
    for (backend, tenant) in [
        (other.to_string(), "workspace"),
        (scope.clone(), "other-tenant"),
    ] {
        assert!(matches!(
            clients.signals_connection(&backend, tenant, SignalsAccess::Operator),
            Err(AppError::Forbidden)
        ));
    }
    // Delivery, Releases and agent routing get an unconnected project's answer.
    assert!(matches!(
        clients.grant(&scope, "workspace"),
        Err(AppError::Forbidden)
    ));

    let keyed = serde_json::from_value(json!({
        "organizationId":Uuid::from_u128(2),"tenantId":"explicit","signalsToken":"keyed-token"
    }))
    .unwrap();
    clients.credentials.insert(scope.clone(), keyed);
    assert!(matches!(
        clients.signals_connection(&scope, "workspace", SignalsAccess::Operator),
        Err(AppError::Forbidden)
    ));
    let (_, token) = clients
        .signals_connection(&scope, "explicit", SignalsAccess::Operator)
        .unwrap();
    assert_eq!(
        token, "keyed-token",
        "an entry keyed by the project stays authoritative"
    );
}

#[tokio::test]
async fn customer_telemetry_reads_only_product_for_the_bound_project() {
    let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let requests = observed.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(move |request: axum::extract::Request| {
            let requests = requests.clone();
            async move {
                requests.lock().unwrap().push(request.uri().to_string());
                Json(json!({"items":[
                    {"tenant_id":"tenant","project_id":"project","scope":"product","environment":"prod"},
                    {"tenant_id":"tenant","project_id":"project","scope":"system","environment":"prod"},
                    {"tenant_id":"tenant","project_id":"project","scope":"inference","environment":"prod"},
                    {"tenant_id":"tenant","project_id":"other","scope":"product","environment":"prod"}
                ]}))
            }
        })).await.unwrap();
    });
    let client = telemetry_clients(&origin, false);
    let sources = client
        .signals_read("project", "tenant", &["v1", "telemetry", "sources"])
        .await
        .unwrap();
    assert_eq!(
        sources["items"].as_array().unwrap().len(),
        1,
        "internal and foreign sources stay private"
    );
    assert_eq!(sources["items"][0]["scope"], "product");
    assert!(observed.lock().unwrap()[0].contains("scope=product"));
    for scope in ["system", "inference", "delivery"] {
        assert!(matches!(
            client
                .signals_read_query(
                    "project",
                    "tenant",
                    &["v1", "telemetry", "traces"],
                    &[("scope", scope)]
                )
                .await,
            Err(super::AppError::Invalid(message)) if message == super::signals_scope::PRODUCT_ONLY
        ));
    }
    assert_eq!(
        observed.lock().unwrap().len(),
        1,
        "scope overrides fail before reaching Signals"
    );
    server.abort();

    // Two projects served by the instance's connection: each reads only its own records,
    // and neither can name the other's Signals project.
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(move || async move {
            let record = |project: Uuid, id: &str| {
                json!({"id":id,"tenant_id":"workspace","project_id":project,"scope":"product"})
            };
            let items = [record(first, "first-credential"), record(second, "second-credential")];
            Json(json!({ "items": items }))
        })).await.unwrap();
    });
    for (project, own, foreign) in [
        (first, "first-credential", second),
        (second, "second-credential", first),
    ] {
        let client = instance_clients(&origin, project);
        let lists: [&[&str]; 2] = [&["v1", "telemetry", "credentials"], &["v1", "incidents"]];
        for path in lists {
            let records = client
                .signals_read(&project.to_string(), "workspace", path)
                .await
                .unwrap();
            let ids: Vec<&str> = records["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|item| item["id"].as_str())
                .collect();
            assert_eq!(ids, [own], "{project} reads {path:?}");
        }
        assert!(matches!(
            client
                .signals_read(
                    &foreign.to_string(),
                    "workspace",
                    &["v1", "telemetry", "credentials"]
                )
                .await,
            Err(super::AppError::Forbidden)
        ));
    }
    server.abort();
}

#[tokio::test]
async fn internal_incident_ids_are_refused_for_customers_and_available_to_operators() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(|| async {
            Json(json!({"id":"incident","tenant_id":"tenant","project_id":"project","scope":"system"}))
        })).await.unwrap();
    });
    assert!(matches!(
        telemetry_clients(&origin, false)
            .signals_read("project", "tenant", &["v1", "incidents", "incident"])
            .await,
        Err(super::AppError::NotFound)
    ));
    let internal = telemetry_clients(&origin, true)
        .signals_read("project", "tenant", &["v1", "incidents", "incident"])
        .await
        .unwrap();
    assert_eq!(internal["scope"], "system");
    server.abort();
}

#[tokio::test]
async fn customer_diagnosis_fails_before_mutation_on_an_old_signals_server() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OldClaim {
        #[serde(rename = "investigation_id")]
        _investigation_id: Option<String>,
    }
    let mutations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = mutations.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(move |Json(_): Json<OldClaim>| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Json(json!({"items":[]}))
                }
            }),
        )
        .await
        .unwrap();
    });
    let client = telemetry_clients(&origin, false);
    for path in [
        vec!["v1", "investigations", "claim"],
        vec!["v1", "investigations", "job", "tools"],
        vec!["v1", "investigations", "job", "results"],
    ] {
        assert!(
            client
                .signals_diagnosis("project", "tenant", &path, "operation", &json!({}))
                .await
                .is_err()
        );
    }
    assert_eq!(mutations.load(std::sync::atomic::Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn only_an_older_signals_makes_error_details_unavailable() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(|request: axum::extract::Request| async move {
                let (status, error) = match request.uri().path() {
                    path if path.contains("/busy") => (503, "telemetry_unavailable"),
                    path if path.contains("/refused") => (400, "invalid_trace_query"),
                    _ => (400, "invalid_trace_id"),
                };
                (
                    StatusCode::from_u16(status).unwrap(),
                    Json(json!({ "error": error })),
                )
            }),
        )
        .await
        .unwrap();
    });
    let project = Uuid::new_v4();
    let client = instance_clients(&origin, project);
    let name = project.to_string();
    let read = |segments: &'static [&'static str]| {
        client.signals_read_query(&name, "workspace", segments, &[("scope", "product")])
    };
    let older = read(&["v1", "telemetry", "traces", "old", "errors"])
        .await
        .unwrap();
    assert_eq!(older["available"], false);
    assert!(matches!(
        read(&["v1", "telemetry", "traces", "busy", "errors"]).await,
        Err(super::AppError::Unavailable(_))
    ));
    for segments in [
        &["v1", "telemetry", "traces", "refused", "errors"][..],
        &["v1", "telemetry", "traces", "old"],
    ] {
        assert!(matches!(
            read(segments).await,
            Err(super::AppError::Invalid(_))
        ));
    }
    server.abort();
}

#[tokio::test]
async fn an_unavailable_signals_read_gives_read_recovery_guidance() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route(
                    "/v1/telemetry/errors",
                    get(|| async { "x".repeat(2 * 1024 * 1024 + 1) }),
                )
                .fallback(|| async {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error":"private backend detail"})),
                    )
                }),
        )
        .await
        .unwrap();
    });
    let project = Uuid::new_v4();
    let client = instance_clients(&origin, project);
    for (segments, scope, message) in [
        (
            &["v1", "telemetry", "traces"][..],
            "product",
            "Signals couldn't load telemetry. Try again in a few minutes or narrow the time range.",
        ),
        (
            &["v1", "telemetry", "traces"][..],
            "system",
            "Signals couldn't load telemetry. Try again in a few minutes or narrow the time range.",
        ),
        (
            &["v1", "telemetry", "errors"][..],
            "product",
            "Signals returned too much telemetry. Narrow the time range.",
        ),
        (
            &["v1", "incidents"][..],
            "product",
            "Signals couldn't load results. Try again in a few minutes.",
        ),
    ] {
        let response = client
            .signals_read_query(
                &project.to_string(),
                "workspace",
                segments,
                &[("scope", scope)],
            )
            .await
            .unwrap_err()
            .into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], message);
    }
    server.abort();
}

#[tokio::test]
async fn a_project_reads_only_the_platform_traces_that_name_it() {
    let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let requests = observed.clone();
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let server =
        tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(move |request: axum::extract::Request| {
            let requests = requests.clone();
            async move {
                requests.lock().unwrap().push(request.uri().to_string());
                // A Signals that ignored the filter: every project's rows come back.
                Json(json!({"items":[
                    {"trace_id":"first","scope":"system","attributed_project_id":first},
                    {"trace_id":"second","scope":"inference","attributed_project_id":second},
                    {"trace_id":"unnamed","scope":"system"}
                ]}))
            }
        })).await.unwrap();
        });
    for (project, own) in [(first, "first"), (second, "second")] {
        let client = instance_clients(&origin, project);
        for scope in ["system", "inference"] {
            let traces = client
                .signals_read_query(
                    &project.to_string(),
                    "workspace",
                    &["v1", "telemetry", "traces"],
                    &[("scope", scope)],
                )
                .await
                .unwrap();
            assert_eq!(traces["items"].as_array().unwrap().len(), 1, "{scope}");
            assert_eq!(traces["items"][0]["trace_id"], own);
        }
        let sent = observed.lock().unwrap().last().unwrap().clone();
        assert!(sent.contains("project_id=system-operations"), "{sent}");
        assert!(
            sent.contains(&format!("attributed_project={project}")),
            "{sent}"
        );
        // Platform metrics are counted for the whole instance: none of them is shown.
        let metrics = client
            .signals_read_query(
                &project.to_string(),
                "workspace",
                &["v1", "telemetry", "metrics"],
                &[("scope", "system")],
            )
            .await
            .unwrap();
        assert_eq!(metrics["items"], json!([]));
    }
    let sent = observed.lock().unwrap().len();
    // A project of another tenant reads no platform telemetry of this instance.
    let mut foreign = instance_clients(&origin, first);
    let keyed = serde_json::from_value(json!({
        "organizationId":Uuid::from_u128(2),"tenantId":"other-tenant","signalsToken":"keyed-token"
    }))
    .unwrap();
    foreign.credentials.insert(first.to_string(), keyed);
    assert!(matches!(
        foreign
            .signals_read_query(
                &first.to_string(),
                "other-tenant",
                &["v1", "telemetry", "traces"],
                &[("scope", "system")],
            )
            .await,
        Err(super::AppError::Invalid(message)) if message == super::signals_scope::PRODUCT_ONLY
    ));
    assert_eq!(observed.lock().unwrap().len(), sent);
    server.abort();
}
