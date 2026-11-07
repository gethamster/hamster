use crate::openshell::{
    config::{Config, Context},
    rpc::Rpc,
    wire,
};
use futures::Stream;
use std::{
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as PollContext, Poll},
};
use tonic::{Request, Response, Status};

/// The gateway's explanation for a refused exec stream, which errors must keep.
pub(super) const REFUSAL: &str = "caller has reached the durable mutation admission limit";

/// Which captured exec stream, or the preview's ForwardTcp stream, the gateway refuses
/// after it has started.
#[derive(Clone, Copy)]
pub(super) enum Refusal {
    Helper,
    Command,
    Kill,
    Forward,
}

#[derive(Clone)]
struct Fixture {
    root: Arc<tempfile::TempDir>,
    creation: Option<Arc<AtomicBool>>,
    capture: Option<Arc<Mutex<Vec<wire::Exec>>>>,
    helper_protocol: &'static str,
    refusal: Option<Refusal>,
    token: String,
}
impl tonic::server::NamedService for Fixture {
    const NAME: &'static str = "openshell.v1.OpenShell";
}
impl tower::Service<http::Request<tonic::body::Body>> for Fixture {
    type Response = http::Response<tonic::body::Body>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, _: &mut PollContext<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        let root = self.root.clone();
        let creation = self.creation.clone();
        let capture = self.capture.clone();
        let helper_protocol = self.helper_protocol;
        let refusal = self.refusal;
        let token = self.token.clone();
        Box::pin(async move {
            if request.uri().path().ends_with("/GetSandboxPolicyStatus") {
                return Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                    .unary(wire::LoadedPolicy, request)
                    .await);
            }
            if request.uri().path().ends_with("/ForwardTcp") {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                let refuse = matches!(refusal, Some(Refusal::Forward));
                return Ok(grpc.streaming(ForwardFixture { refuse }, request).await);
            }
            if request.uri().path().ends_with("/GetSandbox") {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                if creation
                    .as_ref()
                    .is_some_and(|state| !state.load(Ordering::SeqCst))
                {
                    return Ok(grpc.unary(MissingFixture, request).await);
                }
                return Ok(grpc.unary(GetFixture, request).await);
            }
            if request.uri().path().ends_with("/CreateSandbox") {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                return Ok(grpc.unary(CreateFixture(creation.unwrap()), request).await);
            }
            let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
            Ok(grpc
                .streaming(
                    ExecFixture {
                        root,
                        capture,
                        helper_protocol,
                        refusal,
                        token,
                    },
                    request,
                )
                .await)
        })
    }
}
struct ExecFixture {
    root: Arc<tempfile::TempDir>,
    capture: Option<Arc<Mutex<Vec<wire::Exec>>>>,
    helper_protocol: &'static str,
    refusal: Option<Refusal>,
    token: String,
}
impl tonic::server::StreamingService<wire::Input> for ExecFixture {
    type Response = wire::Event;
    type ResponseStream = Pin<Box<dyn Stream<Item = Result<wire::Event, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::Input>>) -> Self::Future {
        let root = self.root.clone();
        let capture = self.capture.clone();
        let helper_protocol = self.helper_protocol;
        let refusal = self.refusal;
        let token = self.token.clone();
        Box::pin(async move {
            if request
                .metadata()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                != Some(format!("Bearer {token}").as_str())
            {
                return Err(Status::unauthenticated("denied"));
            }
            for key in [
                "x-studio-actor-id",
                "x-studio-organization-id",
                "x-studio-conversation-id",
                "x-studio-operation-id",
            ] {
                if !request
                    .metadata()
                    .get(key)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| uuid::Uuid::parse_str(v).is_ok())
                {
                    return Err(Status::permission_denied("context missing"));
                }
            }
            let mut input = request.into_inner();
            let first = input
                .message()
                .await?
                .ok_or_else(|| Status::invalid_argument("start required"))?;
            let Some(wire::input::Payload::Start(mut start)) = first.payload else {
                return Err(Status::invalid_argument("start required"));
            };
            if start.workspace_scope.as_ref().map(|s| s.workspace.as_str()) != Some("test") {
                return Err(Status::permission_denied("workspace"));
            }
            if let Some(capture) = capture {
                let is_protocol = start.command == ["/usr/local/bin/kata-workspace", "protocol"];
                let refused = match refusal {
                    Some(Refusal::Helper) => is_protocol,
                    Some(Refusal::Command) => !is_protocol,
                    Some(Refusal::Kill) => start.command.get(1).is_some_and(|arg| arg == "kill"),
                    Some(Refusal::Forward) | None => false,
                };
                capture.lock().unwrap().push(start);
                let (sender, receiver) = tokio::sync::mpsc::channel(1);
                tokio::spawn(async move {
                    while input.message().await.unwrap().is_some() {}
                    if is_protocol {
                        sender
                            .send(Ok(wire::Event {
                                payload: Some(wire::event::Payload::Stdout(wire::Bytes {
                                    data: helper_protocol.as_bytes().to_vec(),
                                })),
                            }))
                            .await
                            .unwrap();
                    }
                    let event = if refused {
                        Err(Status::resource_exhausted(REFUSAL))
                    } else {
                        Ok(wire::Event {
                            payload: Some(wire::event::Payload::Exit(wire::Exit { exit_code: 0 })),
                        })
                    };
                    let _ = sender.send(event).await;
                });
                return Ok(Response::new(Box::pin(futures::stream::unfold(
                    receiver,
                    |mut receiver| async move { receiver.recv().await.map(|event| (event, receiver)) },
                )) as Self::ResponseStream));
            }
            start.command = local_guest_command(&start.command, root.path());
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut command = tokio::process::Command::new(&start.command[0]);
                command
                    .current_dir(root.path())
                    .args(&start.command[1..])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .kill_on_drop(true);
                let mut child = command.spawn().unwrap();
                let mut stdin = child.stdin.take().unwrap();
                let mut stdout = child.stdout.take().unwrap();
                let mut stderr = child.stderr.take().unwrap();
                let writer = tokio::spawn(async move {
                    // Interactive OpenShell consumes stdin frames, not Start.stdin.
                    while let Some(frame) = input.message().await.unwrap() {
                        if let Some(wire::input::Payload::Stdin(data)) = frame.payload {
                            stdin.write_all(&data).await.unwrap();
                        }
                    }
                    stdin.shutdown().await.unwrap();
                });
                let out = tx.clone();
                let stdout_task = tokio::spawn(async move {
                    let mut bytes = [0u8; 32768];
                    loop {
                        let n = stdout.read(&mut bytes).await.unwrap();
                        if n == 0 {
                            break;
                        }
                        if out
                            .send(Ok(wire::Event {
                                payload: Some(wire::event::Payload::Stdout(wire::Bytes {
                                    data: bytes[..n].to_vec(),
                                })),
                            }))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                let err = tx.clone();
                let stderr_task = tokio::spawn(async move {
                    let mut bytes = [0u8; 32768];
                    loop {
                        let n = stderr.read(&mut bytes).await.unwrap();
                        if n == 0 {
                            break;
                        }
                        if err
                            .send(Ok(wire::Event {
                                payload: Some(wire::event::Payload::Stderr(wire::Bytes {
                                    data: bytes[..n].to_vec(),
                                })),
                            }))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                let status = child.wait().await.unwrap();
                writer.abort();
                let _ = writer.await;
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                let _ = tx
                    .send(Ok(wire::Event {
                        payload: Some(wire::event::Payload::Exit(wire::Exit {
                            exit_code: status.code().unwrap_or(137),
                        })),
                    }))
                    .await;
            });
            Ok(Response::new(
                Box::pin(futures::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|value| (value, rx))
                })) as Self::ResponseStream,
            ))
        })
    }
}
// Only the explicit Linux helper gate executes this binary. Production paths and
// payloads stay unchanged; this fixture pins virtual /sandbox paths to its temp root.
fn local_guest_command(command: &[String], root: &std::path::Path) -> Vec<String> {
    if command[0] == "/usr/local/bin/kata-workspace" {
        let helper = std::env::var("SYSTEM_TEST_KATA_WORKSPACE_BINARY")
            .expect("explicit helper integration gate requires SYSTEM_TEST_KATA_WORKSPACE_BINARY");
        assert!(std::path::Path::new(&helper).is_absolute());
        let mut result = vec![helper, "--root".into(), root.to_string_lossy().into_owned()];
        if command[1] == "run" {
            assert_eq!(command.len(), 4);
            let payload: Vec<String> = serde_json::from_str(&command[3]).unwrap();
            result.extend([
                "run".into(),
                command[2].clone(),
                serde_json::to_string(&local_guest_command(&payload, root)).unwrap(),
            ]);
        } else {
            result.extend_from_slice(&command[1..]);
        }
        result
    } else {
        command
            .iter()
            .map(|arg| arg.replace("/sandbox", &root.to_string_lossy()))
            .collect()
    }
}

struct ForwardFixture {
    /// Answer the opened stream with the gateway's admission refusal.
    refuse: bool,
}
impl tonic::server::StreamingService<wire::ForwardFrame> for ForwardFixture {
    type Response = wire::ForwardFrame;
    type ResponseStream = Pin<Box<dyn Stream<Item = Result<wire::ForwardFrame, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::ForwardFrame>>) -> Self::Future {
        let refuse = self.refuse;
        Box::pin(async move {
            if request.metadata().get("x-openshell-sandbox-id").is_none() {
                return Err(Status::permission_denied("sandbox identity required"));
            }
            let mut frames = request.into_inner();
            let first = frames
                .message()
                .await?
                .ok_or_else(|| Status::invalid_argument("initial frame required"))?;
            let Some(wire::forward::Payload::Init(init)) = first.payload else {
                return Err(Status::invalid_argument("initial frame required"));
            };
            let target = init
                .tcp
                .ok_or_else(|| Status::invalid_argument("TCP target required"))?;
            if target.host != "127.0.0.1"
                || target.port == 0
                || target.port > 65535
                || init.workspace != "test"
            {
                return Err(Status::permission_denied("target denied"));
            }
            if refuse {
                let refusal =
                    futures::stream::once(async { Err(Status::resource_exhausted(REFUSAL)) });
                return Ok(Response::new(Box::pin(refusal) as Self::ResponseStream));
            }
            let tcp = tokio::net::TcpStream::connect(("127.0.0.1", target.port as u16))
                .await
                .map_err(|_| Status::unavailable("target unavailable"))?;
            let (mut reader, mut writer) = tcp.into_split();
            let (sender, receiver) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let input = tokio::spawn(async move {
                    while let Some(frame) = frames.message().await.unwrap() {
                        if let Some(wire::forward::Payload::Data(data)) = frame.payload {
                            writer.write_all(&data).await.unwrap();
                        }
                    }
                    writer.shutdown().await.unwrap();
                });
                let mut bytes = [0u8; 16384];
                loop {
                    let count = reader.read(&mut bytes).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    if sender
                        .send(Ok(wire::ForwardFrame {
                            payload: Some(wire::forward::Payload::Data(bytes[..count].to_vec())),
                        }))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                input.abort();
            });
            Ok(Response::new(Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async move { receiver.recv().await.map(|value| (value, receiver)) },
            )) as Self::ResponseStream))
        })
    }
}
// Decode the spec as raw bytes to verify field presence independently of the client model.
#[derive(Clone, PartialEq, prost::Message)]
struct ObservedCreate {
    #[prost(bytes = "vec", tag = "1")]
    spec: Vec<u8>,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, tag = "6")]
    workload_template: String,
    #[prost(message, optional, tag = "7")]
    workspace_scope: Option<wire::Workspace>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct ObservedSpec {
    #[prost(bytes = "vec", optional, tag = "6")]
    template: Option<Vec<u8>>,
    #[prost(bytes = "vec", tag = "7")]
    policy: Vec<u8>,
    #[prost(string, repeated, tag = "12")]
    command: Vec<String>,
    #[prost(bool, tag = "13")]
    tty: bool,
}
fn valid_routed_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 19
        && !name.contains("--")
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.as_bytes()[name.len() - 1].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
struct MissingFixture;
impl tonic::server::UnaryService<wire::Get> for MissingFixture {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, _: Request<wire::Get>) -> Self::Future {
        std::future::ready(Err(Status::not_found("not created")))
    }
}
struct CreateFixture(Arc<AtomicBool>);
impl tonic::server::UnaryService<ObservedCreate> for CreateFixture {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<ObservedCreate>) -> Self::Future {
        let body = request.into_inner();
        use prost::Message;
        let spec = ObservedSpec::decode(body.spec.as_slice()).unwrap();
        // Match pinned gateway governance: no inline workload override, explicit
        // non-TTY main command, a version-one VM policy, and routable name limits.
        if !valid_routed_name(&body.name)
            || spec.template.is_some()
            || spec.policy != [0x08, 0x01]
            || spec.command != ["/bin/sh", "-c", "while :; do sleep 3600; done"]
            || spec.tty
            || body.workload_template != "system-agent"
            || body
                .workspace_scope
                .as_ref()
                .map(|scope| scope.workspace.as_str())
                != Some("test")
        {
            return std::future::ready(Err(Status::invalid_argument("strict VM policy required")));
        }
        self.0.store(true, Ordering::SeqCst);
        GetFixture.call(Request::new(wire::Get {
            name: body.name,
            workspace_scope: body.workspace_scope,
        }))
    }
}
struct GetFixture;
impl tonic::server::UnaryService<wire::Get> for GetFixture {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Get>) -> Self::Future {
        let body = request.into_inner();
        std::future::ready(Ok(Response::new(wire::SandboxResponse {
            sandbox: Some(wire::Sandbox {
                metadata: Some(wire::Meta {
                    id: "00000000-0000-4000-8000-000000000099".into(),
                    name: body.name,
                    workspace: "test".into(),
                    ..Default::default()
                }),
                spec: Some(wire::Spec {
                    policy: Some(crate::openshell::network::native(
                        &crate::openshell::network_profile::Profile::empty(),
                    )),
                    template: Some(wire::Template {
                        image: Config::fixture().image,
                    }),
                    ..Default::default()
                }),
                status: Some(wire::Status {
                    phase: 2,
                    current_policy_version: 1,
                }),
                provenance: Some(wire::Provenance {
                    name: "system-agent".into(),
                    resource_version: "1".into(),
                }),
            }),
        })))
    }
}
pub(super) async fn fixture() -> (Rpc, tokio::task::JoinHandle<()>) {
    fixture_with_creation(None).await
}
pub(super) async fn fixture_with_creation(
    creation: Option<Arc<AtomicBool>>,
) -> (Rpc, tokio::task::JoinHandle<()>) {
    fixture_options(creation, None, "openshell-kata-workspace/1\n", None).await
}
pub(super) async fn fixture_options(
    creation: Option<Arc<AtomicBool>>,
    capture: Option<Arc<Mutex<Vec<wire::Exec>>>>,
    helper_protocol: &'static str,
    refusal: Option<Refusal>,
) -> (Rpc, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|v| v.0), listener))
    });
    let identity = crate::openshell::identity_fixture::IdentityFixture::start().await;
    let identity_file = identity.path.clone();
    let server = tokio::spawn(async move {
        let _identity = identity;
        tonic::transport::Server::builder()
            .add_service(Fixture {
                root: Arc::new(tempfile::tempdir().unwrap()),
                creation,
                capture,
                helper_protocol,
                refusal,
                token: _identity.token.clone(),
            })
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    let mut config = Config::fixture();
    config.identity_file = identity_file;
    config.endpoint = format!("http://{address}");
    let rpc = Rpc::connect(
        Arc::new(config),
        Context {
            actor_id: "00000000-0000-4000-8000-000000000001".into(),
            organization_id: "00000000-0000-4000-8000-000000000002".into(),
            conversation_id: "00000000-0000-4000-8000-000000000003".into(),
            project_id: "chief".into(),
            external_grant_id: None,
        },
    )
    .await
    .unwrap();
    (rpc, server)
}

pub(super) async fn tls_fixture() -> (
    Config,
    Context,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
) {
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{
            self,
            pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
        },
    };
    let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![leaf.cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())),
    )
    .unwrap();
    tls.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let incoming =
        futures::stream::unfold((listener, acceptor), |(listener, acceptor)| async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                if let Ok(stream) = acceptor.accept(socket).await {
                    return Some((Ok::<_, std::io::Error>(stream), (listener, acceptor)));
                }
            }
        });
    let identity = crate::openshell::identity_fixture::IdentityFixture::start().await;
    let identity_file = identity.path.clone();
    let server = tokio::spawn(async move {
        let _identity = identity;
        tonic::transport::Server::builder()
            .add_service(Fixture {
                root: Arc::new(tempfile::tempdir().unwrap()),
                creation: None,
                capture: None,
                helper_protocol: "openshell-kata-workspace/1\n",
                refusal: None,
                token: _identity.token.clone(),
            })
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    let certificates = tempfile::tempdir().unwrap();
    let ca = certificates.path().join("ca.pem");
    std::fs::write(&ca, leaf.cert.pem()).unwrap();
    let mut config = Config::fixture();
    config.identity_file = identity_file;
    config.endpoint = format!("https://localhost:{port}");
    config.ca_file = Some(ca);
    let context = Context {
        actor_id: "00000000-0000-4000-8000-000000000001".into(),
        organization_id: "00000000-0000-4000-8000-000000000002".into(),
        conversation_id: "00000000-0000-4000-8000-000000000003".into(),
        project_id: "chief".into(),
        external_grant_id: None,
    };
    (config, context, server, certificates)
}
