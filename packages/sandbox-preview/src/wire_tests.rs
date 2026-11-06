//! Actual TLS HTTP/2 gRPC and browser-facing HTTP through the production transport.
use crate::proto::openshell::{datamodel::v1::ObjectMeta, v1::*};
use crate::{
    backend::{Backend, LiveBackend, Target},
    config::Tenant,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Request, Response, StatusCode},
};
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use http_body_util::StreamBody;
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    service::TowerToHyperService,
};
use prost::Message;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

pub(super) struct Server {
    pub(super) origin: String,
    pem: String,
    cancel: CancellationToken,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
impl Server {
    pub(super) async fn new(router: Router) -> Self {
        Self::with_authority(router, "localhost").await
    }
    async fn with_authority(router: Router, authority: &str) -> Self {
        let cert = rcgen::generate_simple_self_signed(vec![authority.into()])
            .expect("fixture certificate");
        let pem = cert.cert.pem();
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("fixture TLS")
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .expect("fixture TLS");
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let tls = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let origin = format!(
            "https://{authority}:{}",
            listener.local_addr().expect("fixture address").port()
        );
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        tokio::spawn(async move {
            loop {
                let accepted =
                    tokio::select! {_=stop.cancelled()=>break,result=listener.accept()=>result};
                let Ok((socket, _)) = accepted else { break };
                let tls = tls.clone();
                let service = TowerToHyperService::new(router.clone());
                let stop = stop.clone();
                tokio::spawn(async move {
                    let stream = tokio::select! {_=stop.cancelled()=>return,result=tls.accept(socket)=>match result {Ok(stream)=>stream,Err(_)=>return}};
                    let builder =
                        hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
                    tokio::select! {_=stop.cancelled()=>{},_=builder.serve_connection_with_upgrades(TokioIo::new(stream),service)=>{}}
                });
            }
        });
        Self {
            origin,
            pem,
            cancel,
        }
    }
}

#[derive(Clone)]
struct Wire {
    actor: Uuid,
    org: Uuid,
    conversation: Uuid,
    id: Uuid,
    active: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    image: String,
    token: String,
    /// A thread preview: Studio resolves this thread and binds its owner sandbox.
    thread: Option<(Uuid, Uuid)>,
    authorizes: Arc<Mutex<Vec<Value>>>,
}
impl Wire {
    fn new(fixture: &crate::tests::Fixture, token: &str) -> Self {
        Self {
            token: token.into(),
            actor: fixture.actor,
            org: fixture.org,
            conversation: fixture.conversation,
            id: fixture.sandbox,
            active: Arc::new(AtomicBool::new(true)),
            seen: Default::default(),
            image: fixture.app.config.tenants["https://tenant-a.tryhamster.dev"]
                .image
                .clone(),
            thread: None,
            authorizes: Default::default(),
        }
    }
}
fn packed<T: Message>(message: T) -> Bytes {
    let bytes = message.encode_to_vec();
    let mut result = vec![0];
    result.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    result.extend(bytes);
    Bytes::from(result)
}
fn grpc(body: Body) -> Response<Body> {
    Response::builder()
        .header("content-type", "application/grpc")
        .body(body)
        .expect("gRPC response")
}
async fn studio(State(w): State<Wire>, request: Request<Body>) -> Response<Body> {
    let path = request.uri().path().to_owned();
    if path == "/internal/sandbox/authorize" {
        assert_eq!(
            request.headers()["authorization"],
            format!("Bearer {}", w.token)
        );
        let value: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 16384).await.expect("body"))
                .expect("JSON");
        assert_eq!(value["actor_id"], w.actor.to_string());
        assert_eq!(value["organization_id"], w.org.to_string());
        assert_eq!(value["conversation_id"], w.conversation.to_string());
        assert_eq!(value["action"], "execute");
        w.authorizes.lock().expect("fixture lock").push(value);
        let owner = w.thread.map(|(thread, project)| {
            json!({"binding_id":thread,"generation":1,
            "sandbox_id":w.id,"workload_template":"thread-minion","project_id":project})
        });
        return axum::Json(
            json!({"authorized":w.active.load(Ordering::SeqCst),"resource_id":Uuid::new_v4(),"owner_binding":owner}),
        )
        .into_response();
    }
    if path == "/internal/sandbox/preview/resolve" {
        assert_eq!(
            request.headers()["authorization"],
            format!("Bearer {}", w.token)
        );
        let value: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 16384).await.expect("body"))
                .expect("JSON");
        let (thread, _) = w.thread.expect("thread fixture");
        assert_eq!(
            value,
            json!({"tenant_id":"tenant-a","actor_id":w.actor,"thread_id":thread,"port":8080})
        );
        return axum::Json(
            json!({"organization_id":w.org,"conversation_id":w.conversation,
            "sandbox_name":"system-work","ready":true}),
        )
        .into_response();
    }
    assert!(
        request.headers()["cookie"]
            .to_str()
            .expect("cookie")
            .ends_with(&"a".repeat(43))
    );
    if !w.active.load(Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let value = if path == "/auth/session" {
        json!({"user":{"id":w.actor,"name":"Owner","email":null},"csrfToken":"c".repeat(43),"organizations":[{"id":w.org,"name":"Tenant"}],"projects":[],"federationMode":"off"})
    } else if path == "/api/v1/conversations" {
        json!([{"id":w.conversation,"orgId":w.org,"title":"System work"}])
    } else if path == format!("/api/v1/conversations/{}/metadata", w.conversation) {
        json!({"id":w.conversation,"orgId":w.org,"applicationId":"system-agent","agentSessionId":"session"})
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    axum::Json(value).into_response()
}
use axum::response::IntoResponse;

async fn read_frame(body: &mut axum::body::BodyDataStream, buffer: &mut BytesMut) -> Option<Bytes> {
    loop {
        if buffer.len() >= 5 {
            assert_eq!(buffer[0], 0);
            let length = u32::from_be_bytes(buffer[1..5].try_into().expect("length")) as usize;
            assert!(length <= 1_048_576);
            if buffer.len() >= length + 5 {
                let mut frame = buffer.split_to(length + 5);
                let _ = frame.split_to(5);
                return Some(frame.freeze());
            }
        }
        buffer.extend_from_slice(&body.next().await?.expect("request data"));
    }
}
async fn access(State(w): State<Wire>, request: Request<Body>) -> Response<Body> {
    assert_eq!(
        request.headers()["authorization"],
        format!("Bearer {}", w.token)
    );
    assert_eq!(request.headers()["x-studio-actor-id"], w.actor.to_string());
    assert_eq!(
        request.headers()["x-studio-conversation-id"],
        w.conversation.to_string()
    );
    if request.uri().path().ends_with("GetSandbox") {
        let raw = to_bytes(request.into_body(), 4096).await.expect("body");
        let get = GetSandboxRequest::decode(&raw[5..]).expect("request");
        assert_eq!(get.name, "system-work");
        let (image, template) = match w.thread {
            Some((_, project)) => (
                format!(
                    "registry.test/snapshots/tenant-a/{project}@sha256:{}",
                    "c".repeat(64)
                ),
                format!("snap-{}", &project.simple().to_string()[..14]),
            ),
            None => (w.image, "system-agent".into()),
        };
        let value = SandboxResponse {
            sandbox: Some(Sandbox {
                metadata: Some(ObjectMeta {
                    id: w.id.to_string(),
                    name: get.name,
                    workspace: "tenant-a".into(),
                    resource_version: 1,
                    labels: std::collections::HashMap::from([(
                        "system.horde.sh/conversation".into(),
                        w.conversation.to_string(),
                    )]),
                    ..Default::default()
                }),
                spec: Some(SandboxSpec {
                    template: Some(SandboxTemplate {
                        image,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                status: Some(SandboxStatus {
                    phase: SandboxPhase::Ready as i32,
                    ..Default::default()
                }),
                created_from_workload_template: Some(SandboxWorkloadTemplateProvenance {
                    name: template,
                    resource_version: "1".into(),
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut trailers = HeaderMap::new();
        trailers.insert("grpc-status", "0".parse().expect("status"));
        let body = StreamBody::new(futures::stream::iter(vec![
            Ok::<_, std::io::Error>(hyper::body::Frame::data(packed(value))),
            Ok(hyper::body::Frame::trailers(trailers)),
        ]));
        return grpc(Body::new(body));
    }
    assert!(request.uri().path().ends_with("ForwardTcp"));
    assert_eq!(
        request.headers()["x-openshell-sandbox-id"],
        w.id.to_string()
    );
    let stream = async_stream::stream! {
        let mut body=request.into_body().into_data_stream();let mut buffer=BytesMut::new();
        let frame=read_frame(&mut body,&mut buffer).await.expect("initial forward");
        let frame=TcpForwardFrame::decode(frame).expect("frame");
        let Some(tcp_forward_frame::Payload::Init(init))=frame.payload else {panic!("expected init")};
        assert_eq!(init.sandbox,"system-work");assert_eq!(init.workspace,"tenant-a");
        let Some(tcp_forward_init::Target::Tcp(tcp))=init.target else {panic!("expected TCP")};
        assert_eq!(tcp.host,"127.0.0.1");assert_eq!(tcp.port,8080);
        let mut http=Vec::new();
        while !http.windows(4).any(|w|w==b"\r\n\r\n") {
            let frame=TcpForwardFrame::decode(read_frame(&mut body,&mut buffer).await.expect("HTTP request")).expect("frame");
            let Some(tcp_forward_frame::Payload::Data(data))=frame.payload else {panic!("expected data")};http.extend(data);
        }
        w.seen.lock().expect("fixture lock").push(String::from_utf8(http).expect("HTTP"));
        let bytes=b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nContent-Type: text/plain\r\nSet-Cookie: studio=evil; Domain=.tryhamster.dev\r\nConnection: close\r\n\r\npreview-ok";
        for chunk in bytes.chunks(17) {yield Ok::<_,std::io::Error>(hyper::body::Frame::data(packed(TcpForwardFrame {payload:Some(tcp_forward_frame::Payload::Data(chunk.to_vec()))})));}
        let mut trailers=HeaderMap::new();trailers.insert("grpc-status","0".parse().expect("status"));yield Ok::<_,std::io::Error>(hyper::body::Frame::trailers(trailers));
    };
    grpc(Body::new(StreamBody::new(stream)))
}

#[tokio::test]
async fn current_identity_session_and_fragmented_forward_preserve_final_guest_bytes() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let fixture = crate::tests::fixture();
    let w = Wire::new(&fixture, &identity.token);
    let studio = Server::new(Router::new().fallback(studio).with_state(w.clone())).await;
    let access = Server::new(Router::new().fallback(access).with_state(w.clone())).await;
    let enrolled = &fixture.app.config.tenants["https://tenant-a.tryhamster.dev"];
    let tenant = Tenant {
        studio_origin: studio.origin.clone(),
        http: crate::config::client(&studio.pem).expect("pinned client"),
        id: enrolled.id.clone(),
        origin: enrolled.origin.clone(),
        identity: system_identity::ServiceClient::load(&identity.path).expect("fixture identity"),
        workspace: enrolled.workspace.clone(),
        image: enrolled.image.clone(),
        template: enrolled.template.clone(),
        version: 1,
        docker: None,
        owner_workloads: vec![],
        snapshot_prefixes: vec![],
    };
    let backend = LiveBackend {
        access: access.origin.clone(),
        ca: access.pem.clone(),
    };
    let user = backend
        .session(&tenant, &fixture.cookie)
        .await
        .expect("actual session");
    assert_eq!(user.id, fixture.actor);
    assert_eq!(
        backend
            .conversation(&tenant, &fixture.cookie, fixture.conversation)
            .await
            .expect("actual conversation"),
        fixture.org
    );
    assert_eq!(
        backend
            .conversations(&tenant, &fixture.cookie, fixture.org)
            .await
            .expect("actual list")
            .as_array()
            .expect("list")
            .len(),
        1
    );
    assert!(
        backend
            .conversations(&tenant, &fixture.cookie, Uuid::new_v4())
            .await
            .is_err(),
        "a valid current-identity session must not accept another organization's rows"
    );
    let target = Target {
        actor: user.id,
        organization: fixture.org,
        conversation: fixture.conversation,
        sandbox: "system-work".into(),
        port: 8080,
        thread: None,
        owner_binding: None,
    };
    backend
        .authorize(&tenant, &target)
        .await
        .expect("actual execute authority");
    let id = backend
        .inspect(&tenant, &target)
        .await
        .expect("actual inspection");
    assert_eq!(id, fixture.sandbox);
    let request = Request::builder()
        .uri("/hello?x=1")
        .header("host", format!("pv-{}.tryhamster.dev", "0".repeat(32)))
        .header("cookie", &fixture.cookie)
        .header("authorization", "never-forward")
        .header("x-studio-private", "never-forward")
        .body(Body::empty())
        .expect("request");
    let response = backend
        .forward(&tenant, &target, id, request, CancellationToken::new())
        .await
        .expect("actual preview");
    assert!(!response.headers().contains_key("set-cookie"));
    assert_eq!(
        to_bytes(response.into_body(), 100)
            .await
            .expect("guest response"),
        "preview-ok"
    );
    {
        let seen = w.seen.lock().expect("fixture lock");
        assert_eq!(seen.len(), 1);
        assert!(seen[0].starts_with("GET /hello?x=1 HTTP/1.1"));
        for blocked in [
            "never-forward",
            "studio-session",
            "authorization:",
            "cookie:",
            "x-studio-",
        ] {
            assert!(!seen[0].contains(blocked));
        }
    }
    w.active.store(false, Ordering::SeqCst);
    assert!(backend.session(&tenant, &fixture.cookie).await.is_err());
    let bad = Tenant {
        http: crate::config::client(&access.pem).expect("other trust"),
        ..tenant
    };
    assert!(backend.session(&bad, &fixture.cookie).await.is_err());
    tokio::time::sleep(Duration::from_millis(5)).await;
}

#[tokio::test]
async fn native_loopback_tls_requires_the_enrolled_ca_and_matching_ip_san() {
    let server = Server::with_authority(
        Router::new().route(
            "/healthz",
            axum::routing::get(|| async { StatusCode::NO_CONTENT }),
        ),
        "127.0.0.1",
    )
    .await;
    let client = crate::config::client(&server.pem).expect("pinned private client");
    let response = client
        .get(format!("{}/healthz", server.origin))
        .send()
        .await
        .expect("verified loopback TLS");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let other = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).expect("unrelated CA");
    assert!(
        crate::config::client(&other.cert.pem())
            .expect("unrelated trust client")
            .get(format!("{}/healthz", server.origin))
            .send()
            .await
            .is_err()
    );
    assert!(
        client
            .get(format!(
                "{}/healthz",
                server.origin.replace("127.0.0.1", "localhost")
            ))
            .send()
            .await
            .is_err(),
        "a trusted certificate cannot bypass SAN verification"
    );
}

#[tokio::test]
async fn a_thread_preview_sends_its_port_at_launch_and_in_the_lease_and_page_loads_add_no_authorize()
 {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let fixture = crate::tests::fixture();
    let thread = Uuid::new_v4();
    let project = Uuid::new_v4();
    let w = Wire {
        thread: Some((thread, project)),
        ..Wire::new(&fixture, &identity.token)
    };
    let studio = Server::new(Router::new().fallback(studio).with_state(w.clone())).await;
    let access = Server::new(Router::new().fallback(access).with_state(w.clone())).await;
    let enrolled = &fixture.app.config.tenants["https://tenant-a.tryhamster.dev"];
    let tenant = Tenant {
        studio_origin: studio.origin.clone(),
        http: crate::config::client(&studio.pem).expect("pinned client"),
        id: enrolled.id.clone(),
        origin: enrolled.origin.clone(),
        identity: system_identity::ServiceClient::load(&identity.path).expect("fixture identity"),
        workspace: enrolled.workspace.clone(),
        image: enrolled.image.clone(),
        template: enrolled.template.clone(),
        version: 1,
        docker: None,
        owner_workloads: vec![],
        snapshot_prefixes: vec!["registry.test/snapshots".into()],
    };
    let config = crate::config::Config {
        deployment_profile: Default::default(),
        preview_domain: "tryhamster.io".into(),
        preview_host_prefix: "pv-tenant-a".into(),
        access_origin: access.origin.clone(),
        access_ca: access.pem.clone(),
        tenants: std::collections::HashMap::from([(tenant.origin.clone(), Arc::new(tenant))]),
    };
    let app = crate::App {
        backend: Arc::new(LiveBackend::new(&config)),
        config: Arc::new(config),
        store: Default::default(),
        limits: Default::default(),
        web: "/missing".into(),
    };
    let control = |path: &str, body: Value| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("host", "tenant-a.tryhamster.dev")
            .header("origin", "https://tenant-a.tryhamster.dev")
            .header("cookie", &fixture.cookie)
            .header("x-studio-csrf", "c".repeat(43))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("control request")
    };
    let response = crate::control_router(app.clone())
        .oneshot(control(
            "/sandbox-previews/launch",
            json!({"thread_id":thread,"port":8080,"operation_id":Uuid::new_v4()}),
        ))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::OK);
    let launch: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.expect("body"))
            .expect("JSON");
    let url = url::Url::parse(launch["url"].as_str().expect("URL")).expect("URL");
    let host = url.host_str().expect("host").to_owned();
    assert!(
        crate::policy::preview_host(&host, "tryhamster.io", "pv-tenant-a"),
        "{host}"
    );
    let response = crate::public_router(app.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__preview/launch")
                .header("host", &host)
                .header("origin", "https://tenant-a.tryhamster.dev")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "ticket={}",
                    launch["ticket"].as_str().expect("ticket")
                )))
                .expect("form"),
        )
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .expect("cookie")
        .split(';')
        .next()
        .expect("pair")
        .to_owned();
    let launched = w.authorizes.lock().expect("fixture lock").len();
    assert_eq!(launched, 2, "launch, then the handoff's check");
    for index in 0..200 {
        let response = crate::public_router(app.clone())
            .oneshot(
                Request::builder()
                    .uri(format!("/assets/{index}.js"))
                    .header("host", &host)
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .expect("guest"),
            )
            .await
            .expect("HTTP");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 100).await.expect("body"),
            "preview-ok"
        );
    }
    assert_eq!(w.seen.lock().expect("fixture lock").len(), 200);
    assert_eq!(
        w.authorizes.lock().expect("fixture lock").len(),
        launched,
        "page loads inside one lease ask Studio nothing"
    );
    let grant = app
        .store
        .lookup(&host, cookie.split_once('=').expect("cookie").1)
        .expect("grant");
    crate::routes::check(&app, &grant)
        .await
        .expect("lease renews");
    let authorizes = w.authorizes.lock().expect("fixture lock");
    assert_eq!(authorizes.len(), launched + 1);
    assert!(
        authorizes.iter().all(|body| body["port"] == 8080),
        "{authorizes:?}"
    );
}

#[tokio::test]
async fn a_conversation_preview_sends_no_port() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let fixture = crate::tests::fixture();
    let w = Wire::new(&fixture, &identity.token);
    let studio = Server::new(Router::new().fallback(studio).with_state(w.clone())).await;
    let enrolled = &fixture.app.config.tenants["https://tenant-a.tryhamster.dev"];
    let tenant = Tenant {
        studio_origin: studio.origin.clone(),
        http: crate::config::client(&studio.pem).expect("pinned client"),
        id: enrolled.id.clone(),
        origin: enrolled.origin.clone(),
        identity: system_identity::ServiceClient::load(&identity.path).expect("fixture identity"),
        workspace: enrolled.workspace.clone(),
        image: enrolled.image.clone(),
        template: enrolled.template.clone(),
        version: 1,
        docker: None,
        owner_workloads: vec![],
        snapshot_prefixes: vec![],
    };
    let backend = LiveBackend {
        access: "https://access.invalid".into(),
        ca: String::new(),
    };
    let target = Target {
        actor: fixture.actor,
        organization: fixture.org,
        conversation: fixture.conversation,
        sandbox: "system-work".into(),
        port: 8080,
        thread: None,
        owner_binding: None,
    };
    backend
        .authorize(&tenant, &target)
        .await
        .expect("authorized");
    let authorizes = w.authorizes.lock().expect("fixture lock");
    assert_eq!(authorizes.len(), 1);
    assert!(authorizes[0].get("port").is_none());
}

#[tokio::test]
async fn a_busy_or_slow_studio_is_unavailable_not_a_denial() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let fixture = crate::tests::fixture();
    let enrolled = &fixture.app.config.tenants["https://tenant-a.tryhamster.dev"];
    for (status, expected) in [
        (
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (StatusCode::REQUEST_TIMEOUT, StatusCode::SERVICE_UNAVAILABLE),
        (StatusCode::BAD_GATEWAY, StatusCode::SERVICE_UNAVAILABLE),
        (StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN),
        (StatusCode::NOT_FOUND, StatusCode::FORBIDDEN),
    ] {
        let studio = Server::new(Router::new().fallback(move || async move { status })).await;
        let tenant = Tenant {
            studio_origin: studio.origin.clone(),
            http: crate::config::client(&studio.pem).expect("pinned client"),
            id: enrolled.id.clone(),
            origin: enrolled.origin.clone(),
            identity: system_identity::ServiceClient::load(&identity.path)
                .expect("fixture identity"),
            workspace: enrolled.workspace.clone(),
            image: enrolled.image.clone(),
            template: enrolled.template.clone(),
            version: 1,
            docker: None,
            owner_workloads: vec![],
            snapshot_prefixes: vec![],
        };
        let backend = LiveBackend {
            access: "https://access.invalid".into(),
            ca: String::new(),
        };
        let error = backend
            .session(&tenant, &fixture.cookie)
            .await
            .err()
            .expect("Studio refused");
        assert_eq!(error.0, expected, "Studio {status}");
    }
}
