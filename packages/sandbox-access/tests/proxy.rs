use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Request, State},
    http::{Response, StatusCode},
    routing::{get, post},
};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    service::TowerToHyperService,
};
use prost::Message;
use rustls::pki_types::pem::PemObject;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use system_sandbox_access::{
    App,
    config::Config,
    identity::Identity,
    proto::openshell::{
        datamodel::v1::{ObjectMeta, WorkspaceSelector, workspace_selector},
        v1::{
            ExecSandboxEvent, ExecSandboxRequest, ExecSandboxStdout, GetSandboxRequest, Sandbox,
            SandboxResponse, exec_sandbox_event,
        },
    },
    proxy::Upstream,
    store::Store,
};
#[cfg(test)]
use tower::ServiceExt;

#[path = "support/signer.rs"]
pub(crate) mod signer;

#[derive(Clone)]
struct ClientAuthenticated(bool);
/// Which of the fixture's two gateway listeners served a request: `docker` or `standard`.
#[derive(Clone)]
struct Gateway(&'static str);
/// Holds the gateway's answer to `method` between `entered` and `release`.
#[derive(Clone)]
pub(crate) struct HeaderHold {
    pub(crate) method: &'static str,
    pub(crate) entered: Arc<tokio::sync::Notify>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}
/// The authorization request of a Studio release before project snapshots,
/// with its `deny_unknown_fields`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LegacyAuthorization {
    tenant_id: Value,
    actor_id: Value,
    organization_id: Value,
    conversation_id: Value,
    operation_id: Value,
    backend_project: Option<Value>,
    action: Value,
    sandbox_ref: Value,
    external_grant_id: Option<Value>,
    #[serde(default)]
    providers: Option<Value>,
    #[serde(default)]
    template_project: Option<Value>,
}

type ProviderWrites =
    Arc<std::sync::Mutex<Vec<(String, String, std::collections::HashMap<String, String>)>>>;

#[derive(Clone)]
pub(crate) struct ServerState {
    pub(crate) allowed: Arc<AtomicBool>,
    /// Every bearer token Studio accepted on an authorization request, in order.
    pub(crate) studio_tokens: Arc<std::sync::Mutex<Vec<String>>>,
    /// Every message a gateway received on a `ForwardTcp` stream, in order.
    pub(crate) forwarded: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    /// A full Studio authorization response replacing `{"authorized": allowed}`.
    pub(crate) studio_reply: Arc<std::sync::Mutex<Option<Value>>>,
    /// A status Studio answers every authorization request with, whatever it would have
    /// decided, and with an empty body.
    pub(crate) studio_status: Arc<std::sync::Mutex<Option<StatusCode>>>,
    /// How long Studio waits before it answers an authorization request.
    pub(crate) studio_delay: Arc<std::sync::Mutex<Option<Duration>>>,
    /// A bearer token Studio answers 403 to, while it authorizes the caller's others.
    pub(crate) studio_refuses: Arc<std::sync::Mutex<Option<String>>>,
    /// Every bearer token an authorization request presented to Studio, in order,
    /// whatever Studio answered.
    pub(crate) studio_asked: Arc<std::sync::Mutex<Vec<String>>>,
    /// Every authorization request body Studio received.
    pub(crate) studio_bodies: Arc<std::sync::Mutex<Vec<Value>>>,
    /// Studio answers as a release before project snapshots, which refuses the
    /// snapshot fields as unknown.
    pub(crate) studio_legacy: Arc<AtomicBool>,
    /// The gateway answers every sandbox lookup with this gRPC status code, as at its
    /// rate limit (8).
    pub(crate) lookup_status: Arc<std::sync::Mutex<Option<u32>>>,
    /// How many of the next sandbox identity lookups the gateway does not decide.
    lookups_undecided: Arc<AtomicUsize>,
    lookups: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    pub(crate) jwk: jsonwebtoken::jwk::Jwk,
    key: Arc<jsonwebtoken::EncodingKey>,
    issuer: String,
    input_closed: Arc<AtomicBool>,
    output_closed: Arc<AtomicBool>,
    input_frames: Arc<AtomicUsize>,
    pub(crate) header_hold: Arc<std::sync::Mutex<Option<HeaderHold>>>,
    pub(crate) admin_calls: Arc<std::sync::Mutex<Vec<String>>>,
    pub(crate) stop_pending: Arc<AtomicBool>,
    pub(crate) retain_sandbox_on_delete: Arc<AtomicBool>,
    pub(crate) sandbox_list_delay: Arc<std::sync::Mutex<Option<Duration>>>,
    initial_policy: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    authorities: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
    pub(crate) members: Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<
                String,
                Vec<system_sandbox_access::proto::openshell::v1::WorkspaceMember>,
            >,
        >,
    >,
    pub(crate) templates: Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<
                String,
                system_sandbox_access::proto::openshell::v1::SandboxWorkloadTemplate,
            >,
        >,
    >,
    pub(crate) sandboxes: Arc<tokio::sync::Mutex<std::collections::HashMap<String, Vec<Sandbox>>>>,
    pub(crate) sandbox_pages: Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<
                String,
                system_sandbox_access::proto::openshell::v1::ListSandboxesResponse,
            >,
        >,
    >,
    pub(crate) workspaces: Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<
                String,
                system_sandbox_access::proto::openshell::datamodel::v1::Workspace,
            >,
        >,
    >,
    /// Provider profiles each gateway stores, keyed `{gateway}/{workspace}/{id}`.
    pub(crate) profiles: Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<
                String,
                system_sandbox_access::proto::openshell::v1::ProviderProfile,
            >,
        >,
    >,
    pub(crate) providers: Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<
                String,
                system_sandbox_access::proto::openshell::datamodel::v1::Provider,
            >,
        >,
    >,
    /// Every stored profile import, by the same key, in order.
    pub(crate) profile_imports: Arc<std::sync::Mutex<Vec<String>>>,
    /// Answers this many upcoming profile lookups as missing, as a lookup that
    /// raced another enrollment's import would see.
    pub(crate) profile_lookup_misses: Arc<std::sync::Mutex<usize>>,
    /// Refuses imports with a validation diagnostic and stores nothing.
    pub(crate) profile_import_refused: Arc<AtomicBool>,
    /// Answers imports with this gRPC status and stores nothing.
    pub(crate) profile_import_status: Arc<std::sync::Mutex<Option<u32>>>,
    /// Every operator provider write: method, provider, credentials or refresh material.
    #[allow(dead_code)]
    pub(crate) provider_writes: ProviderWrites,
    /// Answers the operator's calls of a provider method with this gRPC status
    /// and stores nothing: on every gateway by the method's name, or on one
    /// by `{gateway}/{method}`.
    #[allow(dead_code)]
    pub(crate) provider_refusals: Arc<std::sync::Mutex<std::collections::HashMap<String, u32>>>,
    /// Every operator provider update request, in order.
    #[allow(dead_code)]
    pub(crate) provider_updates: Arc<
        std::sync::Mutex<Vec<system_sandbox_access::proto::openshell::v1::UpdateProviderRequest>>,
    >,
    /// Every operator credential retrieval: provider and minimum remaining lifetime in seconds.
    #[allow(dead_code)]
    pub(crate) credential_reads: Arc<std::sync::Mutex<Vec<(String, i64)>>>,
    /// The expiry a retrieval renews a short credential to. Without one, a credential
    /// short of the requested lifetime is refused, as when the upstream token is shared.
    #[allow(dead_code)]
    pub(crate) credential_renewal: Arc<std::sync::Mutex<Option<prost_types::Timestamp>>>,
    /// Lints profiles as a gateway that silently drops `stable_placeholder`.
    #[allow(dead_code)]
    pub(crate) stable_placeholder_unsupported: Arc<AtomicBool>,
}
pub struct Fixture {
    pub(crate) app: App,
    pub(crate) _dir: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
    pub(crate) state: ServerState,
    pub(crate) token: String,
    /// A second gateway endpoint on the same fixture, for the normal runtime.
    /// Only the crate's unit tests read it, not this integration test.
    #[allow(dead_code)]
    pub(crate) standard_endpoint: String,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
fn openssl_binary() -> &'static str {
    "openssl"
}
fn openssl(args: &[&str]) {
    let output = std::process::Command::new(openssl_binary())
        .args(args)
        .output()
        .expect("test fixture succeeds");
    assert!(output.status.success(), "openssl fixture generation failed");
}
fn p(path: &Path) -> &str {
    path.to_str().expect("test fixture succeeds")
}

fn fixture_signing_key(path: &Path) -> Value {
    signer::write(path, "test").expect("canonical private test signer")
}

pub(crate) async fn fixture() -> Fixture {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().expect("test fixture succeeds");
    let cert = dir.path().join("server.crt");
    let tls_key = dir.path().join("server.key");
    let key = dir.path().join("signing.key");
    let jwks = dir.path().join("jwks.json");
    let client_cert = dir.path().join("client.crt");
    let client_key = dir.path().join("client.key");
    openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        p(&client_key),
        "-out",
        p(&client_cert),
        "-subj",
        "/CN=platform/OU=operator",
        "-addext",
        "basicConstraints=critical,CA:FALSE",
        "-addext",
        "extendedKeyUsage=clientAuth",
        "-days",
        "1",
    ]);
    openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        p(&tls_key),
        "-out",
        p(&cert),
        "-subj",
        "/CN=localhost",
        "-addext",
        "subjectAltName=DNS:localhost",
        "-addext",
        "basicConstraints=critical,CA:FALSE",
        "-addext",
        "extendedKeyUsage=serverAuth",
        "-days",
        "1",
    ]);
    let jwk = fixture_signing_key(&key);
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))
        .expect("private test key");
    std::fs::write(&jwks, json!({"keys":[jwk.clone()]}).to_string())
        .expect("test fixture succeeds");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("listener address");
    let base = format!("https://localhost:{}", address.port());
    let standard_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("standard listener");
    let standard_endpoint = format!(
        "https://localhost:{}",
        standard_listener
            .local_addr()
            .expect("standard listener address")
            .port()
    );
    let state = ServerState {
        key: Arc::new(
            jsonwebtoken::EncodingKey::from_ec_pem(
                &std::fs::read(&key).expect("valid test fixture"),
            )
            .expect("valid test fixture"),
        ),
        issuer: base.clone(),
        allowed: Arc::new(AtomicBool::new(true)),
        studio_tokens: Default::default(),
        forwarded: Default::default(),
        studio_reply: Default::default(),
        studio_status: Default::default(),
        studio_delay: Default::default(),
        studio_refuses: Default::default(),
        studio_asked: Default::default(),
        studio_bodies: Default::default(),
        studio_legacy: Default::default(),
        lookup_status: Default::default(),
        lookups_undecided: Default::default(),
        lookups: Default::default(),
        calls: Arc::new(AtomicUsize::new(0)),
        jwk: serde_json::from_value(jwk).expect("test fixture succeeds"),
        stop_pending: Default::default(),
        sandboxes: Default::default(),
        sandbox_pages: Default::default(),
        workspaces: Default::default(),
        templates: Default::default(),
        input_closed: Arc::new(AtomicBool::new(false)),
        output_closed: Arc::new(AtomicBool::new(false)),
        input_frames: Arc::new(AtomicUsize::new(0)),
        header_hold: Default::default(),
        admin_calls: Default::default(),
        retain_sandbox_on_delete: Default::default(),
        sandbox_list_delay: Default::default(),
        initial_policy: Default::default(),
        authorities: Default::default(),
        members: Default::default(),
        profiles: Default::default(),
        providers: Default::default(),
        profile_imports: Default::default(),
        profile_lookup_misses: Default::default(),
        profile_import_refused: Default::default(),
        profile_import_status: Default::default(),
        provider_writes: Default::default(),
        provider_refusals: Default::default(),
        provider_updates: Default::default(),
        credential_reads: Default::default(),
        credential_renewal: Default::default(),
        stable_placeholder_unsupported: Default::default(),
    };
    let routes = Router::new()
        .route("/.well-known/openid-configuration", get(|State(s):State<ServerState>| async move { Json(json!({"issuer":s.issuer,"jwks_uri":format!("{}/keys",s.issuer),"token_endpoint":format!("{}/token",s.issuer),"introspection_endpoint":format!("{}/introspect",s.issuer)})) }))
        .route("/keys", get(|State(s):State<ServerState>| async move { Json(json!({"keys":[s.jwk]})) }))
        .route("/token", post(|State(s):State<ServerState>, headers:axum::http::HeaderMap| async move {
            use base64::Engine;
            let auth=headers["authorization"].to_str().expect("valid test fixture").strip_prefix("Basic ").expect("valid test fixture");
            let decoded=String::from_utf8(base64::engine::general_purpose::STANDARD.decode(auth).expect("valid test fixture")).expect("valid test fixture");
            let client=decoded.split_once(':').expect("client credentials").0;
            let subject=if client=="policy" { "tenant:tenant-a:network-policy" } else if client=="studio" { "studio:tenant" } else { "verifier" };
            Json(json!({"access_token":mint(&s,subject),"token_type":"Bearer"}))
        }))
        .route("/introspect", post(|State(s):State<ServerState>, axum::Form(form):axum::Form<std::collections::HashMap<String,String>>| async move {
            let mut v=jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::ES384);v.set_audience(&["openshell"]);v.set_issuer(&[&s.issuer]);
            let token=jsonwebtoken::decode::<Value>(&form["token"],&jsonwebtoken::DecodingKey::from_jwk(&s.jwk).expect("valid test fixture"),&v).expect("valid test fixture");
            Json(json!({"active":true,"sub":token.claims["sub"]}))
        }))
        .route(
            "/tenant/{tenant}/internal/sandbox/authorize",
            post(
                |State(state): State<ServerState>,
                 headers: axum::http::HeaderMap,
                 bytes: Bytes| async move {
                    // Studio authenticates the caller first: an expired token gets 401.
                    let token = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.strip_prefix("Bearer "))
                        .unwrap_or_default()
                        .to_owned();
                    state
                        .studio_asked
                        .lock()
                        .expect("studio fixture")
                        .push(token.clone());
                    let delay = *state.studio_delay.lock().expect("studio fixture");
                    if let Some(delay) = delay {
                        tokio::time::sleep(delay).await;
                    }
                    if let Some(status) = *state.studio_status.lock().expect("studio fixture") {
                        return axum::response::IntoResponse::into_response(status);
                    }
                    if expired(&state, &token) {
                        return axum::response::IntoResponse::into_response(
                            StatusCode::UNAUTHORIZED,
                        );
                    }
                    state
                        .studio_tokens
                        .lock()
                        .expect("studio fixture")
                        .push(token.clone());
                    if state.studio_refuses.lock().expect("studio fixture").as_deref()
                        == Some(token.as_str())
                    {
                        return axum::response::IntoResponse::into_response(StatusCode::FORBIDDEN);
                    }
                    let body: Value = serde_json::from_slice(&bytes).expect("studio fixture");
                    state
                        .studio_bodies
                        .lock()
                        .expect("studio fixture")
                        .push(body);
                    if state.studio_legacy.load(Ordering::SeqCst)
                        && let Err(rejection) = Json::<LegacyAuthorization>::from_bytes(&bytes)
                    {
                        return axum::response::IntoResponse::into_response(rejection);
                    }
                    let reply = state.studio_reply.lock().expect("studio fixture").clone();
                    axum::response::IntoResponse::into_response(Json(reply.unwrap_or_else(
                        || json!({"authorized":state.allowed.load(Ordering::SeqCst)}),
                    )))
                },
            ),
        )
        .route("/openshell.v1.OpenShell/{method}", post(upstream))
        .with_state(state.clone());
    std::fs::set_permissions(&cert, std::fs::Permissions::from_mode(0o600))
        .expect("valid test fixture");
    let cert_bytes = std::fs::read(&cert).expect("test certificate");
    let certificates = rustls::pki_types::CertificateDer::pem_slice_iter(&cert_bytes)
        .collect::<Result<Vec<_>, _>>()
        .expect("test certificate");
    let private = rustls::pki_types::PrivateKeyDer::from_pem_slice(
        &std::fs::read(&tls_key).expect("test private key"),
    )
    .expect("test private key");
    let mut client_roots = rustls::RootCertStore::empty();
    for certificate in rustls::pki_types::CertificateDer::pem_slice_iter(
        &std::fs::read(&client_cert).expect("client cert"),
    ) {
        client_roots
            .add(certificate.expect("client certificate"))
            .expect("client trust");
    }
    let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(client_roots))
        .allow_unauthenticated()
        .build()
        .expect("client verifier");
    let tls = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(certificates, private)
        .expect("test fixture succeeds");
    let mut tls = tls;
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let server = tokio::spawn(async move {
        tokio::join!(
            serve(listener, acceptor.clone(), routes.clone(), "docker"),
            serve(standard_listener, acceptor, routes, "standard"),
        );
    });
    let secret = dir.path().join("secret");
    std::fs::write(&secret, "fixture-secret").expect("valid test fixture");
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600))
        .expect("valid test fixture");
    let write_identity = |name: &str, subject: &str| {
        let path = dir.path().join(format!("{name}.json"));
        std::fs::write(&path,json!({"issuer":base,"subject":subject,"audience":"openshell","client_id":name,"client_secret_file":secret,"introspection_client_id":"api","introspection_client_secret_file":secret,"issuer_ca_file":cert,"scopes":["openid"]}).to_string()).expect("valid test fixture");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("valid test fixture");
        path
    };
    let service_identity_file = write_identity("verify", "verifier");
    let policy_identity_file = write_identity("policy", "tenant:tenant-a:network-policy");
    let config = Config {
        listen: "127.0.0.1:0".parse().expect("test fixture succeeds"),
        issuer: base.clone(),
        audience: "openshell".into(),
        gateway_endpoint: base.clone(),
        standard_runtime: None,
        selected_runtime: Default::default(),
        sandbox_image: format!("registry.example/guest@sha256:{}", "a".repeat(64)),
        deployment_profile: Default::default(),
        provider_execution_scope: Default::default(),
        instance_id: None,
        sandbox_resource_profile: Default::default(),
        network_profile_file: None,
        network_profile: None,
        owner_placements: system_sandbox_access::config::test_owner_placements().0,
        owner_policies: system_sandbox_access::config::test_owner_placements().1,
        image_read: None,
        owner_installation_providers: Default::default(),
        owner_image_repository: None,
        tenant_issuer_transport_origin_template: None,
        tenant_issuer_transport_namespaces: None,
        local_images: None,
        studio_endpoint_template: format!("{base}/tenant/{{tenant}}/internal/sandbox/authorize"),
        google_audience: base,
        local_provisioner_token_file: None,
        provisioner_token_file: None,
        provisioner_emails: ["manager@example.iam.gserviceaccount.com".into()].into(),
        state_dir: dir.path().join("state"),
        service_identity_file,
        policy_identity_file,
        private_ca_file: cert.clone(),
        admin_client_cert_file: client_cert,
        admin_client_key_file: client_key,
        authorization_recheck_seconds: 1,
        github_app: None,
        github: None,
        github_api_override: None,
    };
    config.validate().expect("test fixture succeeds");
    let ca = std::fs::read(cert).expect("test fixture succeeds");
    let store = Store::open(&config.state_dir).expect("test fixture succeeds");
    let mut binding = store.prepare("tenant-a").expect("test fixture succeeds");
    binding.studio_ca_pem = Some(String::from_utf8(ca.clone()).expect("public certificate"));
    binding.tenant_principal = system_identity::Principal::new(&config.issuer, "tenant:tenant-a")
        .expect("valid test fixture")
        .gateway_subject();
    binding.policy_principal =
        system_identity::Principal::new(&config.issuer, "tenant:tenant-a:network-policy")
            .expect("valid test fixture")
            .gateway_subject();
    store.publish(binding).expect("test fixture succeeds");
    store
        .register_identity(
            "tenant-a",
            &system_sandbox_access::store::Registration {
                owner_subject: None,
                studio_subject: None,
                principal: system_identity::Principal::new(&config.issuer, "tenant:tenant-a")
                    .expect("valid test fixture"),
                audience: config.audience.clone(),
                issuer_ca_pem: Some(String::from_utf8(ca.clone()).expect("valid test fixture")),
            },
        )
        .expect("valid test fixture");
    let token = mint(&state, "tenant:tenant-a");
    let app = App {
        identity: Identity::load(&config).expect("test fixture succeeds"),
        http: reqwest::Client::builder()
            .http2_prior_knowledge()
            .add_root_certificate(
                reqwest::Certificate::from_pem(&ca).expect("test fixture succeeds"),
            )
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("test fixture succeeds"),
        upstream: Upstream::new(&ca).expect("test fixture succeeds"),
        store,
        config: Arc::new(config),
        limits: Default::default(),
        fences: Default::default(),
        github_apps: Default::default(),
        device_flows: Default::default(),
        drain: Default::default(),
        provider_credentials: Default::default(),
    };
    Fixture {
        app,
        _dir: dir,
        server,
        state,
        token,
        standard_endpoint,
    }
}

/// Register a Studio using the fixture's existing issuer and gateway binding.
pub fn register(fixture: &Fixture, tenant: &str) {
    let store = &fixture.app.store;
    let issuer = fixture.app.config.issuer.clone();
    let ca = store
        .registration("tenant-a")
        .expect("registration")
        .and_then(|r| r.issuer_ca_pem);
    if store.binding(tenant).expect("binding").is_none() {
        let mut binding = store.prepare(tenant).expect("prepare");
        binding.tenant_principal =
            system_identity::Principal::new(&issuer, format!("tenant:{tenant}"))
                .expect("principal")
                .gateway_subject();
        store.publish(binding).expect("publish");
    }
    store
        .register_identity(
            tenant,
            &system_sandbox_access::store::Registration {
                owner_subject: None,
                studio_subject: Some(format!("studio:{tenant}")),
                principal: system_identity::Principal::new(&issuer, format!("tenant:{tenant}"))
                    .expect("principal"),
                audience: fixture.app.config.audience.clone(),
                issuer_ca_pem: ca,
            },
        )
        .expect("register");
}

async fn serve(
    listener: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    routes: Router,
    gateway: &'static str,
) {
    loop {
        let (socket, _) = listener.accept().await.expect("test fixture succeeds");
        let acceptor = acceptor.clone();
        let routes = routes.clone();
        tokio::spawn(async move {
            let socket = acceptor
                .accept(socket)
                .await
                .expect("test fixture succeeds");
            let authenticated = socket
                .get_ref()
                .1
                .peer_certificates()
                .is_some_and(|chain| !chain.is_empty());
            let routes = routes
                .layer(Extension(ClientAuthenticated(authenticated)))
                .layer(Extension(Gateway(gateway)));
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(socket), TowerToHyperService::new(routes))
                .await;
        });
    }
}

pub(crate) fn mint(state: &ServerState, subject: &str) -> String {
    mint_for(state, subject, 300)
}

/// Whether `token` is one of the fixture issuer's tokens and is past its expiry.
fn expired(state: &ServerState, token: &str) -> bool {
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::ES384);
    validation.set_audience(&["openshell"]);
    validation.validate_exp = false;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("valid test fixture")
        .as_secs();
    jsonwebtoken::decode::<Value>(
        token,
        &jsonwebtoken::DecodingKey::from_jwk(&state.jwk).expect("public key"),
        &validation,
    )
    .is_ok_and(|token| token.claims["exp"].as_u64().is_some_and(|exp| exp <= now))
}

/// A token of the fixture issuer that lives `lifetime` seconds.
pub(crate) fn mint_for(state: &ServerState, subject: &str, lifetime: u64) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES384);
    header.kid = Some("test".into());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("valid test fixture")
        .as_secs();
    jsonwebtoken::encode(&header,&json!({"iss":state.issuer,"sub":subject,"aud":"openshell","iat":now,"exp":now+lifetime,"jti":uuid::Uuid::new_v4(),"realm_access":{"roles":["openshell-user"]},"scope":if subject.ends_with(":network-policy"){"config:write"}else{"sandbox:read sandbox:write"}}), &state.key).expect("valid test fixture")
}

async fn upstream(
    State(state): State<ServerState>,
    Extension(authenticated): Extension<ClientAuthenticated>,
    Extension(gateway): Extension<Gateway>,
    request: Request,
) -> Response<Body> {
    use system_sandbox_access::proto::openshell::v1 as v;
    state.calls.fetch_add(1, Ordering::SeqCst);
    let method = request
        .uri()
        .path()
        .rsplit('/')
        .next()
        .expect("method")
        .to_owned();
    if method == "Health" {
        return grpc(v::HealthResponse::default().encode_to_vec(), 0);
    }
    let admin = [
        "CreateWorkspace",
        "GetWorkspace",
        "AddWorkspaceMember",
        "ListWorkspaceMembers",
        "RemoveWorkspaceMember",
        "DeleteWorkspace",
        "ListSandboxes",
        "GetSandboxTemplate",
        "CreateSandboxTemplate",
        "DeleteSandboxTemplate",
        "ListSandboxTemplates",
    ]
    .contains(&method.as_str())
        || (matches!(method.as_str(), "DeleteSandbox" | "StopSandbox") && authenticated.0);
    let no_bearer = !request.headers().contains_key("authorization");
    // Access looks up an abandoned create with its operator identity, without a bearer,
    // and enrollment ensures the fixed provider profiles the same way.
    let operator_lookup = matches!(
        method.as_str(),
        "GetSandbox"
            | "ListProviders"
            | "ListProviderProfiles"
            | "DeleteProviderProfile"
            | "GetProviderProfile"
            | "ImportProviderProfiles"
            | "CreateProvider"
            | "UpdateProvider"
            | "DeleteProvider"
            | "ConfigureProviderRefresh"
            | "GetProvider"
            | "GetProviderCredentials"
            | "LintProviderProfiles"
            | "UpdateProviderProfiles"
    );
    let admin = admin || (operator_lookup && authenticated.0 && no_bearer);
    let claims = if admin {
        serde_json::Value::Null
    } else {
        let header = request.headers()["authorization"]
            .to_str()
            .expect("test authorization");
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::ES384);
        validation.set_audience(&["openshell"]);
        jsonwebtoken::decode::<Value>(
            header.strip_prefix("Bearer ").expect("bearer"),
            &jsonwebtoken::DecodingKey::from_jwk(&state.jwk).expect("public key"),
            &validation,
        )
        .expect("signed scoped identity")
        .claims
    };
    if admin {
        state
            .admin_calls
            .lock()
            .expect("fixture admin calls")
            .push(method.clone());
    }
    if !admin {
        state
            .authorities
            .lock()
            .expect("fixture authorities")
            .push((method.clone(), claims.clone()));
    }
    let hold = state
        .header_hold
        .lock()
        .expect("fixture header hold lock")
        .clone();
    if let Some(hold) = hold
        && hold.method == method
    {
        hold.entered.notify_one();
        hold.release.notified().await;
    }
    if method == "ForwardTcp" {
        // Records every message and sends it back, so a caller sees its data pass.
        let mut input = request.into_body();
        let forwarded = state.forwarded.clone();
        let stream = async_stream::stream! {
            let mut buffer = bytes::BytesMut::new();
            while let Some(Ok(frame)) = input.frame().await {
                if let Ok(data) = frame.into_data() {
                    buffer.extend_from_slice(&data);
                }
                while buffer.len() >= 5 {
                    let length = u32::from_be_bytes(buffer[1..5].try_into().expect("length")) as usize;
                    if buffer.len() < length + 5 {
                        break;
                    }
                    let message = buffer.split_to(length + 5).freeze();
                    forwarded.lock().expect("fixture forwards").push(message[5..].to_vec());
                    yield Ok::<_, std::io::Error>(message);
                }
            }
        };
        return Response::builder()
            .header("content-type", "application/grpc")
            .body(Body::from_stream(stream))
            .expect("stream response");
    }
    if method == "ExecSandboxInteractive" {
        assert_eq!(claims["realm_access"]["roles"], json!(["openshell-user"]));
        let mut input = request.into_body();
        let input_state = state.clone();
        tokio::spawn(async move {
            while let Some(frame) = input.frame().await {
                if frame.is_err() {
                    break;
                }
                input_state.input_frames.fetch_add(1, Ordering::SeqCst);
            }
            input_state.input_closed.store(true, Ordering::SeqCst);
        });
        let stream = async_stream::stream! {let _closed=Closed(state.output_closed.clone());loop{tokio::time::sleep(Duration::from_millis(10)).await;yield Ok::<_,std::io::Error>(frame(vec![1;131072]));}};
        return Response::builder()
            .header("content-type", "application/grpc")
            .body(Body::from_stream(stream))
            .expect("stream response");
    }
    let body = request
        .into_body()
        .collect()
        .await
        .expect("request body")
        .to_bytes();
    assert!(body.len() >= 5);
    if admin {
        assert!(
            authenticated.0,
            "admin RPC must authenticate with a client certificate"
        );
        assert!(no_bearer, "operator mTLS must not carry Authorization");
        let refused = {
            let refusals = state
                .provider_refusals
                .lock()
                .expect("fixture provider refusals");
            refusals
                .get(method.as_str())
                .or_else(|| refusals.get(&format!("{}/{method}", gateway.0)))
                .copied()
        };
        if let Some(status) = refused {
            return grpc(Vec::new(), status);
        }
        return match method.as_str() {
            "GetWorkspace" => {
                let request = v::GetWorkspaceRequest::decode(&body[5..]).expect("get workspace");
                let workspace = state
                    .workspaces
                    .lock()
                    .await
                    .get(&format!("{}/{}", gateway.0, request.name))
                    .cloned();
                match workspace {
                    Some(workspace) => grpc(
                        v::GetWorkspaceResponse {
                            workspace: Some(workspace),
                        }
                        .encode_to_vec(),
                        0,
                    ),
                    None => grpc(Vec::new(), 5),
                }
            }
            "CreateWorkspace" => {
                let request =
                    v::CreateWorkspaceRequest::decode(&body[5..]).expect("create workspace");
                let workspace = system_sandbox_access::proto::openshell::datamodel::v1::Workspace {
                    metadata: Some(ObjectMeta {
                        name: request.name.clone(),
                        labels: request.labels,
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                state
                    .workspaces
                    .lock()
                    .await
                    .insert(format!("{}/{}", gateway.0, request.name), workspace.clone());
                grpc(
                    v::CreateWorkspaceResponse {
                        workspace: Some(workspace),
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "GetSandboxTemplate" => {
                let request =
                    v::GetSandboxTemplateRequest::decode(&body[5..]).expect("template request");
                let key = format!(
                    "{}/{}",
                    selected_workspace(request.workspace_scope),
                    request.name
                );
                match state.templates.lock().await.get(&key).cloned() {
                    Some(template) => grpc(
                        v::SandboxTemplateResponse {
                            template: Some(template),
                        }
                        .encode_to_vec(),
                        0,
                    ),
                    None => grpc(Vec::new(), 5),
                }
            }
            "CreateSandboxTemplate" => {
                let request =
                    v::CreateSandboxTemplateRequest::decode(&body[5..]).expect("template request");
                let workspace = selected_workspace(request.workspace_scope);
                let mut template = request.template.expect("template");
                let metadata = template.metadata.as_mut().expect("metadata");
                let key = format!("{workspace}/{}", metadata.name);
                metadata.id = "fixture-template-id".into();
                metadata.resource_version = 1;
                metadata.workspace = workspace;
                let mut templates = state.templates.lock().await;
                if templates.contains_key(&key) {
                    return grpc(Vec::new(), 6);
                }
                templates.insert(key, template.clone());
                grpc(
                    v::SandboxTemplateResponse {
                        template: Some(template),
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "ListSandboxTemplates" => {
                let request =
                    v::ListSandboxTemplatesRequest::decode(&body[5..]).expect("template request");
                let prefix = format!("{}/", selected_workspace(request.workspace_scope));
                let wanted: Vec<(&str, &str)> = request
                    .label_selector
                    .split(',')
                    .filter_map(|pair| pair.split_once('='))
                    .collect();
                let templates = state
                    .templates
                    .lock()
                    .await
                    .iter()
                    .filter(|(key, template)| {
                        let labels = &template.metadata.as_ref().expect("metadata").labels;
                        key.starts_with(&prefix)
                            && wanted
                                .iter()
                                .all(|(k, v)| labels.get(*k).map(String::as_str) == Some(*v))
                    })
                    .map(|(_, template)| template.clone())
                    .collect();
                grpc(
                    v::ListSandboxTemplatesResponse {
                        templates,
                        next_page_token: String::new(),
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "DeleteSandboxTemplate" => {
                let request =
                    v::DeleteSandboxTemplateRequest::decode(&body[5..]).expect("template request");
                let key = format!(
                    "{}/{}",
                    selected_workspace(request.workspace_scope),
                    request.name
                );
                state.templates.lock().await.remove(&key);
                grpc(
                    v::DeleteSandboxTemplateResponse {
                        outcome: v::DeletionOutcome::Completed as i32,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "AddWorkspaceMember" => {
                let request = v::AddWorkspaceMemberRequest::decode(&body[5..]).expect("membership");
                let workspace = selected_workspace(request.workspace_scope);
                let mut members = state.members.lock().await;
                let members = members.entry(workspace).or_default();
                if members
                    .iter()
                    .any(|member| member.principal_subject == request.principal_subject)
                {
                    return grpc(Vec::new(), 6);
                }
                let member = v::WorkspaceMember {
                    principal_subject: request.principal_subject,
                    role: request.role,
                    ..Default::default()
                };
                members.push(member.clone());
                grpc(
                    v::AddWorkspaceMemberResponse {
                        member: Some(member),
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "ListWorkspaceMembers" => {
                let request = v::ListWorkspaceMembersRequest::decode(&body[5..])
                    .expect("membership readback");
                let members = state
                    .members
                    .lock()
                    .await
                    .get(&selected_workspace(request.workspace_scope))
                    .cloned()
                    .unwrap_or_default();
                grpc(
                    v::ListWorkspaceMembersResponse {
                        members,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "StopSandbox" => {
                let request = v::StopSandboxRequest::decode(&body[5..]).expect("stop");
                let mut all = state.sandboxes.lock().await;
                let workspace = selected_workspace(request.workspace_scope);
                let key = format!("{}/{workspace}", gateway.0);
                let selected = if all.contains_key(&key) {
                    &key
                } else {
                    &workspace
                };
                let sandbox = all
                    .get_mut(selected)
                    .expect("workspace")
                    .iter_mut()
                    .find(|s| s.metadata.as_ref().is_some_and(|m| m.name == request.name))
                    .expect("sandbox");
                let status = sandbox.status.as_mut().expect("status");
                status.phase = if state.stop_pending.load(Ordering::SeqCst) {
                    v::SandboxPhase::Stopping
                } else {
                    v::SandboxPhase::Stopped
                } as i32;
                grpc(
                    v::SandboxResponse {
                        sandbox: Some(sandbox.clone()),
                        ..Default::default()
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "ListSandboxes" => {
                let request = v::ListSandboxesRequest::decode(&body[5..]).expect("list sandboxes");
                let delay = *state.sandbox_list_delay.lock().expect("sandbox list delay");
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                let page = state
                    .sandbox_pages
                    .lock()
                    .await
                    .get(&request.page_token)
                    .cloned();
                if let Some(page) = page {
                    return grpc(page.encode_to_vec(), 0);
                }
                let workspace = selected_workspace(request.workspace_scope);
                let all = state.sandboxes.lock().await;
                let sandboxes = all
                    .get(&format!("{}/{workspace}", gateway.0))
                    .or_else(|| all.get(&workspace))
                    .cloned()
                    .unwrap_or_default();
                grpc(
                    v::ListSandboxesResponse {
                        sandboxes,
                        next_page_token: String::new(),
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "GetSandbox" => {
                let request = GetSandboxRequest::decode(&body[5..]).expect("get sandbox");
                let found = state
                    .sandboxes
                    .lock()
                    .await
                    .get(&selected_workspace(request.workspace_scope))
                    .and_then(|sandboxes| {
                        sandboxes
                            .iter()
                            .find(|sandbox| {
                                sandbox.metadata.as_ref().expect("metadata").name == request.name
                            })
                            .cloned()
                    });
                match found {
                    Some(sandbox) => grpc(
                        SandboxResponse {
                            sandbox: Some(sandbox),
                            ..Default::default()
                        }
                        .encode_to_vec(),
                        0,
                    ),
                    None => grpc(Vec::new(), 5),
                }
            }
            "DeleteSandbox" => {
                let request = v::DeleteSandboxRequest::decode(&body[5..]).expect("delete sandbox");
                assert!(request.allow_missing);
                if !state.retain_sandbox_on_delete.load(Ordering::SeqCst)
                    && let Some(sandboxes) = state
                        .sandboxes
                        .lock()
                        .await
                        .get_mut(&selected_workspace(request.workspace_scope))
                {
                    sandboxes.retain(|sandbox| {
                        sandbox.metadata.as_ref().expect("metadata").name != request.name
                    });
                }
                grpc(v::DeleteSandboxResponse::default().encode_to_vec(), 0)
            }
            "RemoveWorkspaceMember" => {
                let request = v::RemoveWorkspaceMemberRequest::decode(&body[5..])
                    .expect("membership removal");
                if let Some(members) = state
                    .members
                    .lock()
                    .await
                    .get_mut(&selected_workspace(request.workspace_scope))
                {
                    members.retain(|member| member.principal_subject != request.principal_subject);
                }
                grpc(
                    v::RemoveWorkspaceMemberResponse {
                        outcome: v::DeletionOutcome::Completed as i32,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "DeleteWorkspace" => {
                let request =
                    v::DeleteWorkspaceRequest::decode(&body[5..]).expect("delete workspace");
                if state
                    .templates
                    .lock()
                    .await
                    .keys()
                    .any(|key| key.starts_with(&format!("{}/", request.name)))
                {
                    return grpc(Vec::new(), 9);
                }
                let prefix = format!("{}/{}/", gateway.0, request.name);
                if state
                    .providers
                    .lock()
                    .await
                    .keys()
                    .any(|key| key.starts_with(&prefix))
                    || state.profiles.lock().await.iter().any(|(key, profile)| {
                        key.starts_with(&prefix) && profile.scope != "platform"
                    })
                {
                    return grpc(Vec::new(), 9);
                }
                state
                    .workspaces
                    .lock()
                    .await
                    .remove(&format!("{}/{}", gateway.0, request.name));
                grpc(
                    v::DeleteWorkspaceResponse {
                        outcome: v::DeletionOutcome::Completed as i32,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "ListProviders" => {
                let request = v::ListProvidersRequest::decode(&body[5..]).expect("list providers");
                let prefix = format!(
                    "{}/{}/",
                    gateway.0,
                    selected_workspace(request.workspace_scope)
                );
                let mut all: Vec<_> = state
                    .providers
                    .lock()
                    .await
                    .iter()
                    .filter(|(key, _)| key.starts_with(&prefix))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                all.sort_by(|a, b| a.0.cmp(&b.0));
                let start: usize = request.page_token.parse().unwrap_or(0);
                let next = if start + 2 < all.len() {
                    (start + 2).to_string()
                } else {
                    String::new()
                };
                grpc(
                    v::ListProvidersResponse {
                        providers: all
                            .into_iter()
                            .skip(start)
                            .take(2)
                            .map(|(_, value)| value)
                            .collect(),
                        next_page_token: next,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "ListProviderProfiles" => {
                let request =
                    v::ListProviderProfilesRequest::decode(&body[5..]).expect("list profiles");
                let prefix = format!(
                    "{}/{}/",
                    gateway.0,
                    selected_workspace(request.workspace_scope)
                );
                let mut all: Vec<_> = state
                    .profiles
                    .lock()
                    .await
                    .iter()
                    .filter(|(key, _)| key.starts_with(&prefix))
                    .map(|(key, value)| {
                        let mut value = value.clone();
                        if value.scope.is_empty() {
                            value.scope = "workspace".into();
                        }
                        (key.clone(), value)
                    })
                    .collect();
                all.sort_by(|a, b| a.0.cmp(&b.0));
                let start: usize = request.page_token.parse().unwrap_or(0);
                let next = if start + 2 < all.len() {
                    (start + 2).to_string()
                } else {
                    String::new()
                };
                grpc(
                    v::ListProviderProfilesResponse {
                        profiles: all
                            .into_iter()
                            .skip(start)
                            .take(2)
                            .map(|(_, value)| value)
                            .collect(),
                        next_page_token: next,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "DeleteProviderProfile" => {
                let request =
                    v::DeleteProviderProfileRequest::decode(&body[5..]).expect("delete profile");
                assert!(request.allow_missing);
                let workspace = selected_workspace(request.workspace_scope);
                let key = format!("{}/{workspace}/{}", gateway.0, request.id);
                if state.providers.lock().await.iter().any(|(key, provider)| {
                    key.starts_with(&format!("{}/{workspace}/", gateway.0))
                        && provider.r#type == request.id
                }) {
                    return grpc(Vec::new(), 9);
                }
                state.profiles.lock().await.remove(&key);
                grpc(
                    v::DeleteProviderProfileResponse {
                        outcome: v::DeletionOutcome::Completed as i32,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "GetProviderProfile" => {
                let request =
                    v::GetProviderProfileRequest::decode(&body[5..]).expect("profile lookup");
                let key = format!(
                    "{}/{}/{}",
                    gateway.0,
                    selected_workspace(request.workspace_scope),
                    request.id
                );
                let missed = {
                    let mut misses = state
                        .profile_lookup_misses
                        .lock()
                        .expect("fixture profile lookup misses");
                    let missed = *misses > 0;
                    *misses = misses.saturating_sub(1);
                    missed
                };
                let profile = if missed {
                    None
                } else {
                    state.profiles.lock().await.get(&key).cloned()
                };
                match profile {
                    Some(profile) => grpc(
                        v::ProviderProfileResponse {
                            profile: Some(profile),
                        }
                        .encode_to_vec(),
                        0,
                    ),
                    None => grpc(Vec::new(), 5),
                }
            }
            "ImportProviderProfiles" => {
                let request =
                    v::ImportProviderProfilesRequest::decode(&body[5..]).expect("profile import");
                if let Some(status) = *state
                    .profile_import_status
                    .lock()
                    .expect("fixture profile import status")
                {
                    return grpc(Vec::new(), status);
                }
                let workspace = selected_workspace(request.workspace_scope);
                let [item] = request.profiles.as_slice() else {
                    panic!("Access imports one profile at a time");
                };
                let profile = item.profile.clone().expect("imported profile");
                let key = format!("{}/{workspace}/{}", gateway.0, profile.id);
                let mut profiles = state.profiles.lock().await;
                // Like the gateway, an existing id or an invalid profile is refused
                // with a diagnostic and never overwrites what is stored.
                let refusal = if state.profile_import_refused.load(Ordering::SeqCst) {
                    Some(("endpoints[0]", "invalid endpoint".to_owned()))
                } else if profiles.contains_key(&key) {
                    Some((
                        "id",
                        format!("custom provider profile '{}' already exists", profile.id),
                    ))
                } else {
                    None
                };
                if let Some((field, message)) = refusal {
                    return grpc(
                        v::ImportProviderProfilesResponse {
                            diagnostics: vec![v::ProviderProfileDiagnostic {
                                source: item.source.clone(),
                                profile_id: profile.id,
                                field: field.into(),
                                message,
                                severity: "error".into(),
                            }],
                            profiles: Vec::new(),
                            imported: false,
                        }
                        .encode_to_vec(),
                        0,
                    );
                }
                profiles.insert(key.clone(), profile.clone());
                state
                    .profile_imports
                    .lock()
                    .expect("fixture profile imports")
                    .push(key);
                grpc(
                    v::ImportProviderProfilesResponse {
                        diagnostics: Vec::new(),
                        profiles: vec![profile],
                        imported: true,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "CreateProvider" | "UpdateProvider" => {
                let (provider, workspace, expirations, cleared) = if method == "CreateProvider" {
                    let request =
                        v::CreateProviderRequest::decode(&body[5..]).expect("provider create");
                    (
                        request.provider,
                        request.workspace_scope,
                        Default::default(),
                        Vec::new(),
                    )
                } else {
                    let request =
                        v::UpdateProviderRequest::decode(&body[5..]).expect("provider update");
                    state
                        .provider_updates
                        .lock()
                        .expect("fixture provider updates")
                        .push(request.clone());
                    (
                        request.provider,
                        request.workspace_scope,
                        request.credential_expiration_times,
                        request.clear_credential_expiration_keys,
                    )
                };
                let provider = provider.expect("provider");
                let name = provider.metadata.clone().expect("provider name").name;
                let key = format!("{}/{}/{}", gateway.0, selected_workspace(workspace), name);
                let stored = {
                    let mut providers = state.providers.lock().await;
                    // A provider is created once per gateway and workspace,
                    // then only updated until it is deleted.
                    let stored = if method == "CreateProvider" {
                        if providers.contains_key(&key) {
                            return grpc(Vec::new(), 6);
                        }
                        let mut created = provider.clone();
                        created
                            .metadata
                            .get_or_insert_with(Default::default)
                            .resource_version = 1;
                        created
                    } else {
                        // Like the gateway, an update merges into the stored record:
                        // an empty value removes a credential, omitted ones are kept,
                        // and a stale resource version is refused.
                        let Some(existing) = providers.get(&key) else {
                            return grpc(Vec::new(), 5);
                        };
                        let current = existing
                            .metadata
                            .as_ref()
                            .map_or(0, |metadata| metadata.resource_version);
                        let expected = provider
                            .metadata
                            .as_ref()
                            .map_or(0, |metadata| metadata.resource_version);
                        if expected != 0 && expected != current {
                            return grpc(Vec::new(), 10);
                        }
                        let mut merged = existing.clone();
                        for (credential, value) in &provider.credentials {
                            if value.is_empty() {
                                merged.credentials.remove(credential);
                            } else {
                                merged.credentials.insert(credential.clone(), value.clone());
                            }
                        }
                        merged.config.extend(provider.config.clone());
                        for credential in &cleared {
                            merged.credential_expiration_times.remove(credential);
                        }
                        merged.credential_expiration_times.extend(expirations);
                        merged
                            .metadata
                            .get_or_insert_with(Default::default)
                            .resource_version = current + 1;
                        merged
                    };
                    providers.insert(key, stored.clone());
                    stored
                };
                state
                    .provider_writes
                    .lock()
                    .expect("fixture provider writes")
                    .push((method.clone(), name, provider.credentials.clone()));
                grpc(
                    v::ProviderResponse {
                        provider: Some(stored),
                        ..Default::default()
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "GetProvider" => {
                let request = v::GetProviderRequest::decode(&body[5..]).expect("provider lookup");
                let key = format!(
                    "{}/{}/{}",
                    gateway.0,
                    selected_workspace(request.workspace_scope),
                    request.name
                );
                match state.providers.lock().await.get(&key).cloned() {
                    Some(provider) => grpc(
                        v::ProviderResponse {
                            provider: Some(provider),
                            ..Default::default()
                        }
                        .encode_to_vec(),
                        0,
                    ),
                    None => grpc(Vec::new(), 5),
                }
            }
            "GetProviderCredentials" => {
                let request = v::GetProviderCredentialsRequest::decode(&body[5..])
                    .expect("credential retrieval");
                let lifetime = request
                    .minimum_remaining_lifetime
                    .map_or(300, |lifetime| lifetime.seconds);
                state
                    .credential_reads
                    .lock()
                    .expect("fixture credential reads")
                    .push((request.name.clone(), lifetime));
                let key = format!(
                    "{}/{}/{}",
                    gateway.0,
                    selected_workspace(request.workspace_scope),
                    request.name
                );
                let mut providers = state.providers.lock().await;
                let Some(provider) = providers.get_mut(&key) else {
                    return grpc(Vec::new(), 5);
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("fixture clock")
                    .as_secs() as i64;
                let short =
                    |expiries: &std::collections::HashMap<String, prost_types::Timestamp>| {
                        request.credential_keys.iter().any(|credential| {
                            expiries
                                .get(credential)
                                .is_some_and(|expiry| expiry.seconds < now + lifetime)
                        })
                    };
                // Like the gateway, a short credential is refreshed once and stored, or refused.
                if short(&provider.credential_expiration_times) {
                    if let Some(renewed) = *state
                        .credential_renewal
                        .lock()
                        .expect("fixture credential renewal")
                    {
                        for credential in &request.credential_keys {
                            provider
                                .credential_expiration_times
                                .insert(credential.clone(), renewed);
                        }
                        provider
                            .metadata
                            .get_or_insert_with(Default::default)
                            .resource_version += 1;
                    }
                    if short(&provider.credential_expiration_times) {
                        // The gateway's message (provider_credentials.rs:303-305).
                        return Response::builder()
                            .header("content-type", "application/grpc")
                            .header("grpc-status", "9")
                            .header(
                                "grpc-message",
                                "credential cannot meet the requested remaining lifetime",
                            )
                            .body(Body::from(frame(Vec::new())))
                            .expect("grpc response");
                    }
                }
                grpc(
                    v::GetProviderCredentialsResponse {
                        credentials: request
                            .credential_keys
                            .iter()
                            .map(|credential| {
                                (
                                    credential.clone(),
                                    v::ProviderCredentialValue {
                                        value: provider
                                            .credentials
                                            .get(credential)
                                            .filter(|value| !value.is_empty())
                                            .cloned()
                                            .unwrap_or_else(|| "synthetic-credential".into()),
                                        expiration_time: provider
                                            .credential_expiration_times
                                            .get(credential)
                                            .copied(),
                                    },
                                )
                            })
                            .collect(),
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "LintProviderProfiles" => {
                v::LintProviderProfilesRequest::decode(&body[5..]).expect("profile lint");
                grpc(
                    v::LintProviderProfilesResponse {
                        diagnostics: Vec::new(),
                        valid: true,
                        supports_stable_placeholder: !state
                            .stable_placeholder_unsupported
                            .load(Ordering::SeqCst),
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "UpdateProviderProfiles" => {
                let request =
                    v::UpdateProviderProfilesRequest::decode(&body[5..]).expect("profile update");
                let key = format!(
                    "{}/{}/{}",
                    gateway.0,
                    selected_workspace(request.workspace_scope),
                    request.id
                );
                let mut profiles = state.profiles.lock().await;
                let Some(existing) = profiles.get(&key) else {
                    return grpc(Vec::new(), 5);
                };
                if request.expected_resource_version != existing.resource_version {
                    return grpc(Vec::new(), 10);
                }
                let mut profile = request
                    .profile
                    .and_then(|item| item.profile)
                    .expect("updated profile");
                profile.resource_version = existing.resource_version + 1;
                profiles.insert(key, profile.clone());
                grpc(
                    v::UpdateProviderProfilesResponse {
                        diagnostics: Vec::new(),
                        profile: Some(profile),
                        updated: true,
                    }
                    .encode_to_vec(),
                    0,
                )
            }
            "DeleteProvider" => {
                let request =
                    v::DeleteProviderRequest::decode(&body[5..]).expect("provider delete");
                assert!(request.allow_missing, "a missing provider is removed");
                let key = format!(
                    "{}/{}/{}",
                    gateway.0,
                    selected_workspace(request.workspace_scope),
                    request.name
                );
                state.providers.lock().await.remove(&key);
                state
                    .provider_writes
                    .lock()
                    .expect("fixture provider writes")
                    .push((
                        method.clone(),
                        request.name,
                        [("gateway".to_owned(), gateway.0.to_owned())].into(),
                    ));
                grpc(Vec::new(), 0)
            }
            "ConfigureProviderRefresh" => {
                let request = v::ConfigureProviderRefreshRequest::decode(&body[5..])
                    .expect("provider refresh");
                state
                    .provider_writes
                    .lock()
                    .expect("fixture provider writes")
                    .push((method.clone(), request.provider, request.material));
                grpc(Vec::new(), 0)
            }
            _ => grpc(Vec::new(), 12),
        };
    }
    if method == "UpdateConfig" {
        assert_eq!(claims["sub"], "tenant:tenant-a:network-policy");
        assert_eq!(claims["scope"], "config:write");
        assert_eq!(claims["realm_access"]["roles"], json!(["openshell-user"]));
        return grpc(
            v::UpdateConfigResponse {
                version: 2,
                policy_hash: "a".repeat(64),
                ..Default::default()
            }
            .encode_to_vec(),
            0,
        );
    }
    assert_eq!(claims["sub"], "tenant:tenant-a");
    assert!(!claims["scope"].as_str().expect("scope").contains("config:"));
    assert_eq!(claims["realm_access"]["roles"], json!(["openshell-user"]));
    if method == "GetSandbox" {
        state.lookups.fetch_add(1, Ordering::SeqCst);
        let undecided = state
            .lookups_undecided
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if undecided {
            return grpc(Vec::new(), 14);
        }
    }
    if method == "GetSandbox"
        && let Some(status) = *state.lookup_status.lock().expect("fixture lookup")
    {
        return grpc(Vec::new(), status);
    }
    if method == "ExecSandbox" {
        let stream = async_stream::stream! {for _ in 0..100{tokio::time::sleep(Duration::from_millis(100)).await;yield Ok::<_,std::io::Error>(frame(ExecSandboxEvent{payload:Some(exec_sandbox_event::Payload::Stdout(ExecSandboxStdout{data:b"working".to_vec()}))}.encode_to_vec()));}};
        Response::builder()
            .header("content-type", "application/grpc")
            .body(Body::from_stream(stream))
            .expect("stream response")
    } else {
        if let Some(policy) = state
            .initial_policy
            .lock()
            .expect("fixture initial policy")
            .clone()
        {
            return grpc(
                RawSandboxResponse {
                    sandbox: Some(RawSandbox {
                        metadata: Some(ObjectMeta {
                            id: "fixture-sandbox-id".into(),
                            name: "job".into(),
                            ..Default::default()
                        }),
                        spec: Some(RawSpec {
                            policy: Some(policy),
                        }),
                    }),
                }
                .encode_to_vec(),
                0,
            );
        }
        grpc(
            SandboxResponse {
                sandbox: Some(Sandbox {
                    metadata: Some(ObjectMeta {
                        id: "fixture-sandbox-id".into(),
                        name: "job".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .encode_to_vec(),
            0,
        )
    }
}

// Preserve unknown native policy bytes to exercise the real proxy decoder boundary.
#[derive(Clone, PartialEq, prost::Message)]
struct RawSandboxResponse {
    #[prost(message, optional, tag = "1")]
    sandbox: Option<RawSandbox>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct RawSandbox {
    #[prost(message, optional, tag = "1")]
    metadata: Option<ObjectMeta>,
    #[prost(message, optional, tag = "2")]
    spec: Option<RawSpec>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct RawSpec {
    #[prost(bytes = "vec", optional, tag = "7")]
    policy: Option<Vec<u8>>,
}
fn grpc(bytes: Vec<u8>, status: u32) -> Response<Body> {
    Response::builder()
        .header("content-type", "application/grpc")
        .header("grpc-status", status.to_string())
        .body(Body::from(frame(bytes)))
        .expect("grpc response")
}

pub(crate) fn frame(payload: Vec<u8>) -> Bytes {
    let mut result = vec![0];
    result.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    result.extend(payload);
    result.into()
}
fn scope(workspace: &str) -> Option<WorkspaceSelector> {
    Some(WorkspaceSelector {
        selection: Some(workspace_selector::Selection::Workspace(workspace.into())),
    })
}
pub(crate) fn request(f: &Fixture, method: &str, payload: Vec<u8>) -> http::Request<Body> {
    let operation = if method == "UpdateConfig" {
        system_sandbox_access::proto::openshell::v1::UpdateConfigRequest::decode(payload.as_slice())
            .expect("update fixture")
            .request_id
    } else {
        uuid::Uuid::new_v4().to_string()
    };
    http::Request::builder()
        .method("POST")
        .uri(format!("/openshell.v1.OpenShell/{method}"))
        .header("content-type", "application/grpc")
        .header("authorization", format!("Bearer {}", f.token))
        .header("x-studio-actor-id", uuid::Uuid::new_v4().to_string())
        .header("x-studio-organization-id", uuid::Uuid::new_v4().to_string())
        .header("x-studio-conversation-id", uuid::Uuid::new_v4().to_string())
        .header("x-studio-operation-id", operation)
        .header("x-openshell-sandbox-id", "fixture-sandbox-id")
        .body(Body::from(frame(payload)))
        .expect("test fixture succeeds")
}

fn assert_policy_denied(response: &Response<Body>, code: &str) {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/grpc");
    let status = tonic::Status::from_header_map(response.headers()).expect("gRPC refusal");
    assert_eq!(status.code(), tonic::Code::PermissionDenied);
    assert!(status.message().starts_with(&format!("{code}: ")));
}

#[tokio::test]
async fn refused_create_returns_grpc_permission_denied_without_json_frames() {
    use system_sandbox_access::proto::openshell::{
        sandbox::v1::SandboxPolicy,
        v1::{CreateSandboxRequest, SandboxSpec},
    };
    let f = fixture().await;
    let mut registration = f
        .app
        .store
        .registration("tenant-a")
        .expect("registration")
        .expect("tenant");
    registration.owner_subject = Some("tenant:tenant-a:owner".into());
    registration.studio_subject = Some("tenant:tenant-a:studio".into());
    f.app
        .store
        .register_identity("tenant-a", &registration)
        .expect("registered roles");
    let mut binding = f
        .app
        .store
        .binding("tenant-a")
        .expect("binding")
        .expect("tenant");
    binding.owner_principal = Some(
        system_identity::Principal::new(&f.app.config.issuer, "tenant:tenant-a:owner")
            .expect("owner principal")
            .gateway_subject(),
    );
    f.app.store.publish(binding).expect("owner binding");
    let app = system_sandbox_access::router(f.app.clone());
    for (subject, workspace, spec, code, reason) in [
        (
            "tenant:tenant-a:studio",
            "tenant-a",
            None,
            "method_denied",
            "unsupported method",
        ),
        (
            "tenant:tenant-a:owner",
            "tenant-b",
            None,
            "target_denied",
            "workspace mismatch",
        ),
        (
            "tenant:tenant-a:owner",
            "tenant-a",
            None,
            "target_denied",
            "missing target",
        ),
        (
            "tenant:tenant-a:owner",
            "tenant-a",
            Some(SandboxSpec {
                policy: Some(SandboxPolicy {
                    version: 1,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            "target_denied",
            "placement differs from the operator-pinned template and policy",
        ),
    ] {
        let payload = CreateSandboxRequest {
            name: "job".into(),
            workspace_scope: scope(workspace),
            workload_template: "unapproved-template".into(),
            spec,
            ..Default::default()
        }
        .encode_to_vec();
        let mut call = request(&f, "CreateSandbox", payload);
        call.headers_mut().remove("x-openshell-sandbox-id");
        call.headers_mut().insert(
            "authorization",
            format!("Bearer {}", mint(&f.state, subject))
                .parse()
                .expect("bearer header"),
        );
        let response = app.clone().oneshot(call).await.expect("proxy response");
        assert_policy_denied(&response, code);
        let status = tonic::Status::from_header_map(response.headers()).expect("gRPC status");
        assert_eq!(status.message(), format!("{code}: {reason}"));
        assert!(
            response
                .into_body()
                .collect()
                .await
                .expect("empty gRPC refusal")
                .to_bytes()
                .is_empty(),
            "trailers-only refusal must not expose JSON as a compression flag"
        );
    }
    let response = app
        .oneshot(request(&f, "CreateSandbox", vec![0xff; 32]))
        .await
        .expect("malformed protobuf refusal");
    assert_policy_denied(&response, "target_denied");
    let status = tonic::Status::from_header_map(response.headers()).expect("gRPC status");
    assert_eq!(
        status.message(),
        "target_denied: request does not match the supported protocol"
    );
    assert!(
        response
            .into_body()
            .collect()
            .await
            .expect("empty gRPC refusal")
            .to_bytes()
            .is_empty()
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    assert!(
        f.state
            .studio_bodies
            .lock()
            .expect("authorization calls")
            .is_empty()
    );
}

#[tokio::test]
async fn authorization_and_workspace_checks_precede_real_grpc_forwarding() {
    let f = fixture().await;
    let app = system_sandbox_access::router(f.app.clone());
    let other = GetSandboxRequest {
        name: "job".into(),
        workspace_scope: scope("tenant-b"),
    }
    .encode_to_vec();
    assert_policy_denied(
        &app.clone()
            .oneshot(request(&f, "GetSandbox", other))
            .await
            .expect("test fixture succeeds"),
        "target_denied",
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    let own = GetSandboxRequest {
        name: "job".into(),
        workspace_scope: scope("tenant-a"),
    }
    .encode_to_vec();
    f.state.allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        app.clone()
            .oneshot(request(&f, "GetSandbox", own.clone()))
            .await
            .expect("test fixture succeeds")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    f.state.allowed.store(true, Ordering::SeqCst);
    let response = app
        .oneshot(request(&f, "GetSandbox", own))
        .await
        .expect("test fixture succeeds");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        !response
            .into_body()
            .collect()
            .await
            .expect("test fixture succeeds")
            .to_bytes()
            .is_empty()
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn scoped_policy_updates_require_identity_and_operator_network_ceiling_before_forwarding() {
    use system_sandbox_access::{
        network_profile::Profile,
        proto::openshell::{
            sandbox::v1::{NetworkBinary, NetworkEndpoint, NetworkPolicyRule, SandboxPolicy},
            v1::UpdateConfigRequest,
        },
    };
    let mut f = fixture().await;
    let profile_path = f._dir.path().join("network.json");
    std::fs::write(
        &profile_path,
        br#"{"version":1,"tcp_allow":[{"host":"example.com","port":443}]}"#,
    )
    .expect("operator ceiling");
    let config = Config {
        network_profile: Some(Profile::load(&profile_path).expect("profile")),
        network_profile_file: Some(profile_path),
        ..f.app.config.as_ref().clone()
    };
    f.app.config = Arc::new(config);
    let app = system_sandbox_access::router(f.app.clone());
    let update = UpdateConfigRequest {
        sandbox: "job".into(),
        workspace_scope: scope("tenant-a"),
        expected_resource_version: 1,
        request_id: uuid::Uuid::new_v4().to_string(),
        policy: Some(SandboxPolicy {
            version: 1,
            network_policies: [(
                "tcp".into(),
                NetworkPolicyRule {
                    name: "tcp".into(),
                    binaries: vec![NetworkBinary { path: "/**".into() }],
                    endpoints: vec![NetworkEndpoint {
                        host: "example.com".into(),
                        port: 443,
                        protocol: "tcp".into(),
                        tls: 1,
                        ..Default::default()
                    }],
                },
            )]
            .into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    *f.state
        .initial_policy
        .lock()
        .expect("fixture initial policy") = Some(
        update
            .policy
            .as_ref()
            .expect("initial policy")
            .encode_to_vec(),
    );
    let mut missing_identity = request(&f, "UpdateConfig", update.encode_to_vec());
    missing_identity
        .headers_mut()
        .remove("x-openshell-sandbox-id");
    assert_eq!(
        app.clone()
            .oneshot(missing_identity)
            .await
            .expect("response")
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    let mut mismatched_operation = request(&f, "UpdateConfig", update.encode_to_vec());
    mismatched_operation.headers_mut().insert(
        "x-studio-operation-id",
        uuid::Uuid::new_v4()
            .to_string()
            .parse()
            .expect("operation header"),
    );
    assert_eq!(
        app.clone()
            .oneshot(mismatched_operation)
            .await
            .expect("response")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    let mut widened = update.clone();
    widened
        .policy
        .as_mut()
        .expect("policy")
        .network_policies
        .get_mut("tcp")
        .expect("rule")
        .endpoints[0]
        .port = 22;
    assert_policy_denied(
        &app.clone()
            .oneshot(request(&f, "UpdateConfig", widened.encode_to_vec()))
            .await
            .expect("response"),
        "target_denied",
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    f.state.allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        app.clone()
            .oneshot(request(&f, "UpdateConfig", update.encode_to_vec()))
            .await
            .expect("response")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    f.state.allowed.store(true, Ordering::SeqCst);
    let initial = f
        .state
        .initial_policy
        .lock()
        .expect("fixture initial policy")
        .clone();
    let mut unknown = initial.clone().expect("initial policy");
    unknown.extend_from_slice(&[0x98, 0x06, 0x01]);
    let unsupported = SandboxPolicy {
        version: 1,
        filesystem: Some(Default::default()),
        ..Default::default()
    }
    .encode_to_vec();
    for baseline in [
        None,
        Some(
            SandboxPolicy {
                version: 1,
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        Some(unknown),
        Some(unsupported),
    ] {
        *f.state
            .initial_policy
            .lock()
            .expect("fixture initial policy") = baseline;
        let before = f.state.calls.load(Ordering::SeqCst);
        assert_eq!(
            app.clone()
                .oneshot(request(&f, "UpdateConfig", update.encode_to_vec()))
                .await
                .expect("response")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            f.state.calls.load(Ordering::SeqCst),
            before + 1,
            "baseline denial permits only the guarded read, never the update"
        );
    }
    *f.state
        .initial_policy
        .lock()
        .expect("fixture initial policy") = initial;
    let before = f.state.calls.load(Ordering::SeqCst);
    assert_eq!(
        app.oneshot(request(&f, "UpdateConfig", update.encode_to_vec()))
            .await
            .expect("response")
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.state.calls.load(Ordering::SeqCst),
        before + 2,
        "UUID guard lookup precedes the authorized update"
    );
    let authorities = f.state.authorities.lock().expect("fixture authorities");
    let update = authorities
        .iter()
        .find(|(method, _)| method == "UpdateConfig")
        .expect("forwarded scoped policy update");
    assert_eq!(update.1["sub"], "tenant:tenant-a:network-policy");
    assert_eq!(update.1["scope"], "config:write");
    for (method, claims) in authorities
        .iter()
        .filter(|(method, _)| method != "UpdateConfig")
    {
        assert_eq!(claims["sub"], "tenant:tenant-a", "{method}");
        assert!(!claims["scope"].as_str().expect("scope").contains("config:"));
    }
}

#[tokio::test]
async fn no_network_admin_authority_is_minted_without_operator_opt_in() {
    use system_sandbox_access::proto::openshell::{
        sandbox::v1::SandboxPolicy, v1::UpdateConfigRequest,
    };
    let f = fixture().await;
    let request_body = UpdateConfigRequest {
        sandbox: "job".into(),
        workspace_scope: scope("tenant-a"),
        expected_resource_version: 1,
        request_id: uuid::Uuid::new_v4().to_string(),
        policy: Some(SandboxPolicy {
            version: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    let app = system_sandbox_access::router(f.app.clone());
    assert_eq!(
        app.oneshot(request(&f, "UpdateConfig", request_body.encode_to_vec()))
            .await
            .expect("response")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
    assert!(f.state.authorities.lock().expect("authorities").is_empty());
}

#[tokio::test]
async fn a_studio_that_cannot_answer_is_unavailable_and_only_its_decision_is_a_denial() {
    let f = fixture().await;
    let app = system_sandbox_access::router(f.app.clone());
    let own = GetSandboxRequest {
        name: "job".into(),
        workspace_scope: scope("tenant-a"),
    }
    .encode_to_vec();
    let answered = |status: Option<u16>| {
        *f.state.studio_status.lock().expect("studio fixture") =
            status.map(|status| StatusCode::from_u16(status).expect("an HTTP status"));
        let call = app.clone().oneshot(request(&f, "GetSandbox", own.clone()));
        async move { call.await.expect("test fixture succeeds").status() }
    };
    // A lifecycle owner parks a 403 until the desired state changes. While Studio
    // restarts for a release it decides nothing, so the owner must retry instead.
    for status in [500, 502, 503, 504] {
        assert_eq!(
            answered(Some(status)).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "Studio answered {status}"
        );
    }
    // Studio did not accept the caller's token; the next token may be accepted.
    assert_eq!(answered(Some(401)).await, StatusCode::UNAUTHORIZED);
    assert_eq!(answered(Some(403)).await, StatusCode::FORBIDDEN);
    assert_eq!(answered(Some(429)).await, StatusCode::FORBIDDEN);
    assert_eq!(
        f.state.calls.load(Ordering::SeqCst),
        0,
        "nothing reached the gateway"
    );
    f.state.allowed.store(false, Ordering::SeqCst);
    assert_eq!(answered(None).await, StatusCode::FORBIDDEN);
    f.state.allowed.store(true, Ordering::SeqCst);
    assert_eq!(answered(None).await, StatusCode::OK);
}

#[tokio::test]
async fn a_sandbox_lookup_the_gateway_declines_is_reported_as_the_gateways_refusal() {
    let f = fixture().await;
    let app = system_sandbox_access::router(f.app.clone());
    let command = ExecSandboxRequest {
        sandbox: "job".into(),
        workspace_scope: scope("tenant-a"),
        command: vec!["true".into()],
        ..Default::default()
    }
    .encode_to_vec();
    let answered = |status: Option<u32>| {
        *f.state.lookup_status.lock().expect("fixture lookup") = status;
        let call = app
            .clone()
            .oneshot(request(&f, "ExecSandbox", command.clone()));
        async move { call.await.expect("test fixture succeeds") }
    };
    // The gateway's rate limit (ResourceExhausted) on the lookup before the call: the
    // caller reads the same refusal a direct call gets, not a sandbox conflict.
    let declined = answered(Some(8)).await;
    assert_eq!(declined.status(), StatusCode::OK);
    assert_eq!(declined.headers()["content-type"], "application/grpc");
    let status = tonic::Status::from_header_map(declined.headers()).expect("gRPC refusal");
    assert_eq!(status.code(), tonic::Code::ResourceExhausted);
    // A gateway that stays unavailable is a gateway failure, which callers retry.
    let before = f.state.lookups.load(Ordering::SeqCst);
    assert_eq!(answered(Some(14)).await.status(), StatusCode::BAD_GATEWAY);
    assert!(
        f.state.lookups.load(Ordering::SeqCst) - before > 1,
        "the lookup is asked again before the refusal"
    );
    // An absent sandbox is an answer: it is not asked again.
    let before = f.state.lookups.load(Ordering::SeqCst);
    assert_eq!(answered(Some(5)).await.status(), StatusCode::CONFLICT);
    assert_eq!(f.state.lookups.load(Ordering::SeqCst) - before, 1);
    assert_eq!(answered(None).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_sandbox_lookup_the_gateway_did_not_decide_is_asked_again() {
    // Foundry, 18 November 2026: about seven times an hour the gateway answered
    // `Unavailable` to one lookup because its identity provider gave it no answer for
    // that call. Access refused the call with 502. Three of those calls in two hours were
    // the thread owner's forward of a model reply into a workspace sandbox, which cannot
    // be made again, so each one ended a Chief turn.
    let f = fixture().await;
    let app = system_sandbox_access::router(f.app.clone());
    let command = ExecSandboxRequest {
        sandbox: "job".into(),
        workspace_scope: scope("tenant-a"),
        command: vec!["true".into()],
        ..Default::default()
    }
    .encode_to_vec();
    f.state.lookups_undecided.store(2, Ordering::SeqCst);
    let admitted = app
        .oneshot(request(&f, "ExecSandbox", command))
        .await
        .expect("test fixture succeeds");
    assert_eq!(admitted.status(), StatusCode::OK);
    assert_eq!(
        f.state.lookups.load(Ordering::SeqCst),
        3,
        "two undecided lookups, then the one the gateway answered"
    );
}

#[tokio::test]
async fn active_stream_is_closed_when_studio_revokes_access() {
    let f = fixture().await;
    let app = system_sandbox_access::router(f.app.clone());
    let command = ExecSandboxRequest {
        sandbox: "job".into(),
        workspace_scope: scope("tenant-a"),
        command: vec!["sleep".into(), "20".into()],
        ..Default::default()
    }
    .encode_to_vec();
    let response = app
        .oneshot(request(&f, "ExecSandbox", command))
        .await
        .expect("test fixture succeeds");
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    assert!(body.frame().await.expect("test fixture succeeds").is_ok());
    f.state.allowed.store(false, Ordering::SeqCst);
    let closed = tokio::time::timeout(Duration::from_secs(4), async {
        while let Some(frame) = body.frame().await {
            if frame.is_err() {
                return true;
            }
        }
        false
    })
    .await
    .expect("test fixture succeeds");
    assert!(closed, "revoked stream must terminate with an error");
}

#[tokio::test]
async fn unread_exec_responses_do_not_block_another_upstream_response() {
    let f = fixture().await;
    let request = |method: &str| {
        http::Request::builder()
            .method("POST")
            .uri(format!(
                "{}/openshell.v1.OpenShell/{method}",
                f.app.config.gateway_endpoint
            ))
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {}", f.token))
            .body(Body::empty())
            .expect("upstream request")
    };
    let mut exports = Vec::new();
    for _ in 0..3 {
        exports.push(
            f.app
                .upstream
                .request(request("ExecSandboxInteractive"))
                .await
                .expect("gateway request"),
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let response = f
        .app
        .upstream
        .request(request("Health"))
        .await
        .expect("health response");
    let result = tokio::time::timeout(Duration::from_secs(2), response.into_body().collect()).await;
    drop(exports);
    assert!(
        result.is_ok(),
        "unread exec streams consumed the shared connection window"
    );
    assert!(result.expect("request deadline").is_ok());
}

#[tokio::test]
async fn proxy_does_not_publish_a_competing_identity_issuer() {
    let fixture = fixture().await;
    let router = system_sandbox_access::router(fixture.app.clone());
    let response = router
        .oneshot(
            http::Request::builder()
                .uri("/.well-known/openid-configuration")
                .body(Body::empty())
                .expect("valid test fixture"),
        )
        .await
        .expect("valid test fixture");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

struct Closed(Arc<AtomicBool>);
impl Drop for Closed {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn revocation_cancels_both_directions_when_response_is_not_polled() {
    use system_sandbox_access::proto::openshell::v1::{ExecSandboxInput, exec_sandbox_input};
    let f = fixture().await;
    let app = system_sandbox_access::router(f.app.clone());
    let start = ExecSandboxInput {
        payload: Some(exec_sandbox_input::Payload::Start(ExecSandboxRequest {
            sandbox: "job".into(),
            workspace_scope: scope("tenant-a"),
            command: vec!["cat".into()],
            ..Default::default()
        })),
    }
    .encode_to_vec();
    let mut request = request(&f, "ExecSandboxInteractive", start.clone());
    let outgoing = async_stream::stream! {yield Ok::<_,std::io::Error>(frame(start));loop{tokio::time::sleep(Duration::from_millis(20)).await;yield Ok(frame(ExecSandboxInput{payload:Some(exec_sandbox_input::Payload::Stdin(vec![5;4096]))}.encode_to_vec()));}};
    *request.body_mut() = Body::from_stream(outgoing);
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    // Deliberately hold the response without polling any body frames.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(f.state.input_frames.load(Ordering::SeqCst) > 0);
    f.state.allowed.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(4), async {
        while !f.state.input_closed.load(Ordering::SeqCst)
            || !f.state.output_closed.load(Ordering::SeqCst)
        {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("revocation closes upstream input and output independently of client reads");
    let frames = f.state.input_frames.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(frames, f.state.input_frames.load(Ordering::SeqCst));
    drop(response);
}

fn selected_workspace(scope: Option<WorkspaceSelector>) -> String {
    match scope
        .expect("workspace selector")
        .selection
        .expect("named workspace")
    {
        workspace_selector::Selection::Workspace(name) => name,
        _ => panic!("explicit workspace required"),
    }
}

/// Passes TCP connections on to `to` until the returned task is aborted. After that
/// nothing listens on the returned port: a connection to it is refused.
async fn relay(to: String) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("relay port");
    let port = listener.local_addr().expect("relay address").port();
    let task = tokio::spawn(async move {
        while let Ok((mut inbound, _)) = listener.accept().await {
            let to = to.clone();
            tokio::spawn(async move {
                if let Ok(mut outbound) = tokio::net::TcpStream::connect(to).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    });
    (port, task)
}

#[tokio::test]
async fn lifecycle_waiting_for_gateway_headers_ends_unavailable_when_studio_gives_no_decision() {
    use system_sandbox_access::proto::openshell::v1::CreateSandboxRequest;
    let fixture = fixture().await;
    // Studio is reached through a relay, so it can become unreachable while the
    // gateway still holds the call, as when Studio restarts for a release.
    let template = &fixture.app.config.studio_endpoint_template;
    let authority = template
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .expect("fixture Studio address");
    let (port, studio) = relay(authority.to_owned()).await;
    let mut config = (*fixture.app.config).clone();
    // The fixture's certificate names `localhost`.
    config.studio_endpoint_template = template.replacen(authority, &format!("localhost:{port}"), 1);
    let mut access = fixture.app.clone();
    access.config = Arc::new(config);
    let hold = HeaderHold {
        method: "CreateSandbox",
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    };
    *fixture
        .state
        .header_hold
        .lock()
        .expect("fixture header hold lock") = Some(hold.clone());
    let payload = CreateSandboxRequest {
        name: "job".into(),
        workspace_scope: scope("tenant-a"),
        spec: Some(system_sandbox_access::proto::openshell::v1::SandboxSpec {
            policy: Some(
                system_sandbox_access::proto::openshell::sandbox::v1::SandboxPolicy {
                    version: 1,
                    ..Default::default()
                },
            ),
            ..Default::default()
        }),
        ..Default::default()
    }
    .encode_to_vec();
    let mut request = request(&fixture, "CreateSandbox", payload);
    request.headers_mut().remove("x-openshell-sandbox-id");
    // The call holds a token with three seconds left: without Studio's decision it
    // may stay open that long and no longer.
    let token = mint_for(&fixture.state, "tenant:tenant-a", 3);
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}").parse().expect("bearer header"),
    );
    let app = system_sandbox_access::router(access);
    let response = tokio::spawn(async move { app.oneshot(request).await.expect("proxy response") });
    tokio::time::timeout(Duration::from_secs(3), hold.entered.notified())
        .await
        .expect("Studio authorized the call and the gateway holds its response headers");
    studio.abort();
    let _ = studio.await;
    let response = tokio::time::timeout(Duration::from_secs(8), response)
        .await
        .expect("the call ends when its token expires without a decision")
        .expect("proxy response joins");
    // A lifecycle owner parks a 403. Studio refused nothing here, so the owner must
    // be able to retry.
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("error body")
        .to_bytes();
    let body: Value = serde_json::from_slice(&body).expect("error body is JSON");
    assert_eq!(body["error"]["code"], "authorization_unavailable");
    hold.release.notify_one();
}

#[tokio::test]
async fn lifecycle_waiting_for_gateway_headers_is_cancelled_by_actual_authority_revocation() {
    use system_sandbox_access::proto::openshell::v1::CreateSandboxRequest;
    let fixture = fixture().await;
    let hold = HeaderHold {
        method: "CreateSandbox",
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    };
    *fixture
        .state
        .header_hold
        .lock()
        .expect("fixture header hold lock") = Some(hold.clone());
    let payload = CreateSandboxRequest {
        name: "job".into(),
        workspace_scope: scope("tenant-a"),
        spec: Some(system_sandbox_access::proto::openshell::v1::SandboxSpec {
            policy: Some(
                system_sandbox_access::proto::openshell::sandbox::v1::SandboxPolicy {
                    version: 1,
                    ..Default::default()
                },
            ),
            ..Default::default()
        }),
        ..Default::default()
    }
    .encode_to_vec();
    let mut request = request(&fixture, "CreateSandbox", payload);
    request.headers_mut().remove("x-openshell-sandbox-id");
    let app = system_sandbox_access::router(fixture.app.clone());
    let response = tokio::spawn(async move { app.oneshot(request).await.expect("proxy response") });
    tokio::time::timeout(Duration::from_secs(3), hold.entered.notified())
        .await
        .expect("real authenticated upstream reached and holding response headers");
    assert!(
        !response.is_finished(),
        "no headers are available from the held gateway"
    );
    fixture.state.allowed.store(false, Ordering::SeqCst);
    let response = tokio::time::timeout(Duration::from_secs(4), response)
        .await
        .expect("authority recheck cancels lifecycle while gateway headers remain unavailable")
        .expect("proxy response joins");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    hold.release.notify_one();
}

#[tokio::test]
async fn standalone_studio_keeps_request_identity_and_workspace_checks() {
    use system_sandbox_access::config::DeploymentProfile;
    let mut f = fixture().await;
    let state_dir = f._dir.path().join("standalone");
    let config = Config {
        deployment_profile: DeploymentProfile::Standalone,
        provider_execution_scope: Default::default(),
        instance_id: Some("studio".into()),
        listen: "127.0.0.1:17320".parse().expect("loopback"),
        google_audience: "https://127.0.0.1:17321".into(),
        gateway_endpoint: "https://127.0.0.1:29670".into(),
        standard_runtime: None,
        selected_runtime: Default::default(),
        studio_endpoint_template: "https://127.0.0.1:17311/internal/sandbox/authorize".into(),
        state_dir,
        ..f.app.config.as_ref().clone()
    };
    config.validate().expect("standalone configuration");
    let store = Store::open_for_profile(
        &config.state_dir,
        config.deployment_profile,
        config.instance_id.as_deref(),
    )
    .expect("private standalone state");
    let mut binding = store.prepare("studio").expect("Studio identity");
    binding.tenant_principal = system_identity::Principal::new(&config.issuer, "tenant:tenant-a")
        .expect("valid test fixture")
        .gateway_subject();
    store
        .register_identity(
            "studio",
            &system_sandbox_access::store::Registration {
                owner_subject: None,
                studio_subject: None,
                principal: system_identity::Principal::new(&config.issuer, "tenant:tenant-a")
                    .expect("valid test fixture"),
                audience: config.audience.clone(),
                issuer_ca_pem: Some(
                    std::fs::read_to_string(&config.private_ca_file).expect("valid test fixture"),
                ),
            },
        )
        .expect("valid test fixture");
    store.publish(binding).expect("test enrollment");
    f.app.store = store;
    f.app.config = Arc::new(config);
    let app = system_sandbox_access::router(f.app.clone());
    let own = GetSandboxRequest {
        name: "job".into(),
        workspace_scope: scope("studio"),
    }
    .encode_to_vec();
    let mut missing_actor = request(&f, "GetSandbox", own.clone());
    missing_actor.headers_mut().remove("x-studio-actor-id");
    assert_eq!(
        app.clone()
            .oneshot(missing_actor)
            .await
            .expect("response")
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let mut duplicate_actor = request(&f, "GetSandbox", own.clone());
    duplicate_actor.headers_mut().append(
        "x-studio-actor-id",
        uuid::Uuid::new_v4().to_string().parse().expect("header"),
    );
    assert_eq!(
        app.clone()
            .oneshot(duplicate_actor)
            .await
            .expect("response")
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let mut bad_token = request(&f, "GetSandbox", own);
    bad_token.headers_mut().insert(
        "authorization",
        "Bearer caller-selected".parse().expect("header"),
    );
    assert_eq!(
        app.clone()
            .oneshot(bad_token)
            .await
            .expect("response")
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let other = GetSandboxRequest {
        name: "job".into(),
        workspace_scope: scope("tenant-a"),
    }
    .encode_to_vec();
    assert_policy_denied(
        &app.clone()
            .oneshot(request(&f, "GetSandbox", other))
            .await
            .expect("response"),
        "target_denied",
    );
    let response = app
        .oneshot(
            http::Request::builder()
                .method("PUT")
                .uri("/v1/tenants/studio/workspace")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "profile never replaces verified provisioner identity"
    );
    assert_eq!(f.state.calls.load(Ordering::SeqCst), 0);
}

fn model_call_hold(f: &Fixture) -> http::Request<Body> {
    http::Request::builder()
        .method("POST")
        .uri("/v1/owner/model-calls")
        .header("authorization", format!("Bearer {}", f.token))
        .body(Body::empty())
        .expect("test fixture succeeds")
}

#[tokio::test]
async fn a_stop_waits_for_a_held_model_call_and_refuses_new_ones() {
    let f = fixture().await;
    let app = system_sandbox_access::router(f.app.clone());
    let anonymous = http::Request::builder()
        .method("POST")
        .uri("/v1/owner/model-calls")
        .body(Body::empty())
        .expect("test fixture succeeds");
    let refused = app
        .clone()
        .oneshot(anonymous)
        .await
        .expect("test fixture succeeds");
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(f.app.drain.open(), 0);

    let held = app
        .clone()
        .oneshot(model_call_hold(&f))
        .await
        .expect("test fixture succeeds");
    assert_eq!(held.status(), StatusCode::OK);
    assert_eq!(f.app.drain.open(), 1);

    let drain = f.app.drain.clone();
    let stop = tokio::spawn(async move { drain.finish(Duration::from_secs(30)).await });
    // The stop is under way: a new call is refused before it is sent anywhere.
    let late = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = app
                .clone()
                .oneshot(model_call_hold(&f))
                .await
                .expect("test fixture succeeds");
            if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                return response;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a stopping service refuses new holds");
    let body = late
        .into_body()
        .collect()
        .await
        .expect("test fixture succeeds")
        .to_bytes();
    let body: Value = serde_json::from_slice(&body).expect("JSON refusal");
    assert_eq!(body["error"]["code"], "stopping");
    assert!(!stop.is_finished(), "the held call is still in progress");

    // The caller closes its request when the sandbox has the whole response.
    drop(held);
    let unfinished = tokio::time::timeout(Duration::from_secs(5), stop)
        .await
        .expect("the stop ends with the last held call")
        .expect("test fixture succeeds");
    assert_eq!(unfinished, 0);
}

/// What a restart does to a stream in progress. The platform stops the service with
/// SIGTERM. While the owner holds a hosted model call, the service keeps serving: the
/// stream that carries the response keeps flowing, and only new calls are refused. It
/// stops when the call ends.
#[tokio::test]
async fn sigterm_ends_no_stream_while_a_model_call_is_held() {
    // Listening starts here, before the signal is sent: an unhandled SIGTERM would end
    // the test process.
    let stop = system_sandbox_access::drain::stop_requests();
    let f = fixture().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test fixture succeeds");
    let origin = format!("http://{}", listener.local_addr().expect("bound"));
    let mut served = tokio::spawn(system_sandbox_access::serve(listener, f.app.clone(), stop));
    // HTTP/2 over TCP, as the owner's channel speaks it.
    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .expect("test fixture succeeds");
    let hold = || {
        client
            .post(format!("{origin}/v1/owner/model-calls"))
            .bearer_auth(&f.token)
            .send()
    };
    let held = hold().await.expect("test fixture succeeds");
    assert_eq!(held.status(), StatusCode::OK);

    // A stream through the proxy: the gateway sends a frame every 100 ms for 10 seconds.
    let command = ExecSandboxRequest {
        sandbox: "job".into(),
        workspace_scope: scope("tenant-a"),
        command: vec!["sleep".into(), "20".into()],
        ..Default::default()
    }
    .encode_to_vec();
    let (parts, body) = request(&f, "ExecSandbox", command).into_parts();
    let body = body.collect().await.expect("fixture body").to_bytes();
    let mut stream = client
        .post(format!("{origin}{}", parts.uri))
        .headers(parts.headers)
        .body(body)
        .send()
        .await
        .expect("test fixture succeeds");
    assert_eq!(stream.status(), StatusCode::OK);
    assert!(stream.chunk().await.expect("stream").is_some());

    let terminated = std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .expect("test fixture succeeds");
    assert!(terminated.success());

    // New calls are refused once the stop request has arrived.
    tokio::time::timeout(Duration::from_secs(5), async {
        while hold().await.expect("still serving").status() != StatusCode::SERVICE_UNAVAILABLE {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a stopping service refuses new holds");
    // The stream in progress keeps flowing for as long as the call is held.
    let flowing = tokio::time::Instant::now();
    while flowing.elapsed() < Duration::from_secs(2) {
        let frame = tokio::time::timeout(Duration::from_secs(1), stream.chunk())
            .await
            .expect("the stream keeps flowing after SIGTERM")
            .expect("the stream is not cut");
        assert!(frame.is_some(), "the stream ended early");
    }
    assert!(
        !served.is_finished(),
        "the service stopped during a held call"
    );

    // The sandbox has the whole response: the owner lets go, and the service stops.
    drop(held);
    tokio::time::timeout(Duration::from_secs(5), &mut served)
        .await
        .expect("the service stops when the last held call ends")
        .expect("test fixture succeeds")
        .expect("served without error");
}
