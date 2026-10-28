use super::{
    config::{Config, Context},
    rpc::Rpc,
    wire,
};
use bytes::Bytes;
use futures::Stream;
use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as PollContext, Poll},
};
use tonic::{Request, Response, Status};

#[derive(Clone)]
struct Fixture {
    root: Arc<tempfile::TempDir>,
    creation: Option<Arc<AtomicBool>>,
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
        Box::pin(async move {
            if request.uri().path().ends_with("/ForwardTcp") {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                return Ok(grpc.streaming(ForwardFixture, request).await);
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
            Ok(grpc.streaming(ExecFixture { root }, request).await)
        })
    }
}
struct ExecFixture {
    root: Arc<tempfile::TempDir>,
}
impl tonic::server::StreamingService<wire::Input> for ExecFixture {
    type Response = wire::Event;
    type ResponseStream = Pin<Box<dyn Stream<Item = Result<wire::Event, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::Input>>) -> Self::Future {
        let root = self.root.clone();
        Box::pin(async move {
            if request
                .metadata()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                != Some("Bearer test-token-000000000000000000000000")
            {
                return Err(Status::unauthenticated("denied"));
            }
            for key in [
                "x-foundry-actor-id",
                "x-foundry-organization-id",
                "x-foundry-conversation-id",
                "x-foundry-operation-id",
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
            let prefix = root.path().to_string_lossy();
            start.command = start
                .command
                .iter()
                .map(|arg| {
                    let arg=arg.replace("/sandbox", &prefix);
                    if cfg!(target_os="macos") && arg.contains("'/proc/'") {
                        format!("import subprocess\n{}",arg
                            .replace("open('/proc/'+str(p.pid)+'/stat').read().rsplit(')',1)[1].split()[19]", "subprocess.check_output(['ps','-o','lstart=','-p',str(p.pid)],text=True).strip()")
                            .replace("open('/proc/'+str(p['pid'])+'/stat').read().rsplit(')',1)[1].split()[19]", "subprocess.check_output(['ps','-o','lstart=','-p',str(p['pid'])],text=True).strip()"))
                    } else {arg}
                })
                .collect();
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
                    stdin.write_all(&start.stdin).await.unwrap();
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
struct ForwardFixture;
impl tonic::server::StreamingService<wire::ForwardFrame> for ForwardFixture {
    type Response = wire::ForwardFrame;
    type ResponseStream = Pin<Box<dyn Stream<Item = Result<wire::ForwardFrame, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::ForwardFrame>>) -> Self::Future {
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
        // SandboxSpec.policy (tag 7), length 2, SandboxPolicy.version (tag 1) = 1.
        // No filesystem, process, network, or inline template fields are present.
        if body.spec != [0x3a, 0x02, 0x08, 0x01]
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
                    policy: None,
                    template: Some(wire::Template {
                        image: Config::fixture().image,
                    }),
                }),
                status: Some(wire::Status { phase: 2 }),
                provenance: Some(wire::Provenance {
                    name: "system-agent".into(),
                    resource_version: "1".into(),
                }),
            }),
        })))
    }
}
async fn fixture() -> (Rpc, tokio::task::JoinHandle<()>) {
    fixture_with_creation(None).await
}
async fn fixture_with_creation(
    creation: Option<Arc<AtomicBool>>,
) -> (Rpc, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|v| v.0), listener))
    });
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(Fixture {
                root: Arc::new(tempfile::tempdir().unwrap()),
                creation,
            })
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    let mut config = Config::fixture();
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
#[tokio::test]
async fn native_grpc_stream_roundtrips_binary_stdin_stdout_and_exit() {
    let (rpc, server) = fixture().await;
    let input = Bytes::from((0..512 * 1024).map(|i| (i % 251) as u8).collect::<Vec<_>>());
    let (sender,mut output)=rpc.exec(wire::Exec{sandbox:"system-test".into(),command:vec!["python3".into(),"-c".into(),"import sys;sys.stdout.buffer.write(sys.stdin.buffer.read());sys.stderr.write('finished');sys.exit(7)".into()],workspace_scope:rpc.scope(),request_id:uuid::Uuid::new_v4().to_string(),..Default::default()}).await.unwrap();
    let writer = tokio::spawn({
        let input = input.clone();
        async move {
            for chunk in input.chunks(32768) {
                sender
                    .send(wire::Input {
                        payload: Some(wire::input::Payload::Stdin(chunk.to_vec())),
                    })
                    .await
                    .unwrap();
            }
        }
    });
    let mut actual = Vec::new();
    let mut stderr = Vec::new();
    let mut exit = None;
    while let Some(event) = output.message().await.unwrap() {
        match event.payload {
            Some(wire::event::Payload::Stdout(bytes)) => actual.extend(bytes.data),
            Some(wire::event::Payload::Stderr(bytes)) => stderr.extend(bytes.data),
            Some(wire::event::Payload::Exit(value)) => exit = Some(value.exit_code),
            None => {}
        }
    }
    writer.await.unwrap();
    assert_eq!(actual, input);
    assert_eq!(stderr, b"finished");
    assert_eq!(exit, Some(7));
    server.abort();
}
#[tokio::test]
async fn native_grpc_denial_does_not_return_a_live_stream() {
    let (rpc, server) = fixture().await;
    let mut request = wire::Exec {
        sandbox: "system-test".into(),
        command: vec!["true".into()],
        workspace_scope: Some(wire::Workspace {
            workspace: "other".into(),
        }),
        request_id: uuid::Uuid::new_v4().to_string(),
        ..Default::default()
    };
    assert!(rpc.exec(request.clone()).await.is_err());
    request.workspace_scope = rpc.scope();
    let mut bad = rpc.clone();
    bad.context.actor_id = "forged".into();
    assert!(bad.exec(request).await.is_err());
    server.abort();
}

#[tokio::test]
async fn resume_rejects_replaced_identity_and_changed_template() {
    let (rpc, server) = fixture().await;
    let observed = rpc.find("system-test").await.unwrap().unwrap();
    assert!(
        rpc.verify(
            &observed,
            "system-test",
            Some("00000000-0000-4000-8000-000000000099")
        )
        .is_ok()
    );
    assert!(
        rpc.verify(
            &observed,
            "system-test",
            Some("00000000-0000-4000-8000-000000000088")
        )
        .is_err()
    );
    let mut changed = observed.clone();
    changed.metadata.as_mut().unwrap().workspace = "other".into();
    assert!(rpc.verify(&changed, "system-test", None).is_err());
    changed = observed.clone();
    changed.provenance.as_mut().unwrap().resource_version = "2".into();
    assert!(rpc.verify(&changed, "system-test", None).is_err());
    let remote = super::session::Remote::new(
        rpc.config.clone(),
        "system-test".into(),
        Some("00000000-0000-4000-8000-000000000088".into()),
    );
    assert!(remote.admit(rpc.context.clone()).await.is_err());
    server.abort();
}

#[tokio::test]
async fn resumed_remote_transfers_binary_files_and_cancels_real_process_group() {
    use adam::{InternalSandboxSession, SandboxSpawnOptions};
    let (rpc, server) = fixture().await;
    let remote = Arc::new(super::session::Remote::new(
        rpc.config.clone(),
        "system-test".into(),
        Some("00000000-0000-4000-8000-000000000099".into()),
    ));
    remote.admit(rpc.context.clone()).await.unwrap();
    let mut other = rpc.context.clone();
    other.actor_id = "00000000-0000-4000-8000-000000000004".into();
    assert!(remote.admit(other).await.is_err());
    let session = adam_sandbox::build_sandbox_session(remote.clone());
    let bytes = Bytes::from(
        (0..1024 * 1024)
            .map(|i| (i % 239) as u8)
            .collect::<Vec<_>>(),
    );
    session
        .write_binary_file("file.bin", bytes.clone())
        .await
        .unwrap();
    assert_eq!(
        session.read_binary_file("file.bin").await.unwrap().unwrap(),
        bytes
    );
    assert!(
        session
            .read_binary_file("absent.bin")
            .await
            .unwrap()
            .is_none()
    );
    let broken = Box::pin(futures::stream::iter(vec![
        Ok(Bytes::from_static(b"incomplete")),
        Err(adam::BoxError::from("source read failed")),
    ]));
    assert!(session.write_file("file.bin", broken).await.is_err());
    assert_eq!(
        session.read_binary_file("file.bin").await.unwrap().unwrap(),
        bytes,
        "failed uploads cannot replace an existing file"
    );
    let link=session.run(SandboxSpawnOptions{cmd:"python3".into(),args:vec!["-c".into(),"import os;os.symlink('/etc/passwd','/sandbox/file-link');os.symlink('/tmp','/sandbox/directory-link')".into()],..Default::default()}).await.unwrap();
    assert_eq!(link.exit_code, 0);
    assert!(session.read_binary_file("file-link").await.is_err());
    assert!(
        session
            .write_binary_file("directory-link/outside", Bytes::from_static(b"blocked"))
            .await
            .is_err()
    );

    let process = remote
        .spawn(SandboxSpawnOptions {
            cmd: "python3".into(),
            args: vec![
                "-c".into(),
                "import time;print('ready',flush=True);time.sleep(60)".into(),
            ],
            ..Default::default()
        })
        .await
        .unwrap();
    let mut output = process.stdout();
    let ready = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        futures::StreamExt::next(&mut output),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(ready, b"ready\n"[..]);
    drop(output);
    process.kill().await.unwrap();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(10), process.wait())
            .await
            .unwrap()
            .unwrap(),
        137
    );
    drop(process);
    server.abort();
}

#[tokio::test]
async fn private_preview_forwards_tcp_through_gateway_with_immutable_identity() {
    use futures::TryStreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let target = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut input = Vec::new();
        stream.read_to_end(&mut input).await.unwrap();
        assert_eq!(input, b"GET / HTTP/1.0\r\n\r\n");
        stream
            .write_all(b"HTTP/1.0 200 OK\r\n\r\npreview")
            .await
            .unwrap();
    });
    let (mut rpc, server) = fixture().await;
    rpc.sandbox_id = Some("00000000-0000-4000-8000-000000000099".into());
    let input = Box::pin(futures::stream::once(async {
        Bytes::from_static(b"GET / HTTP/1.0\r\n\r\n")
    }));
    let response = rpc
        .forward("system-test", port, input)
        .await
        .unwrap()
        .try_fold(Vec::new(), |mut bytes, data| async move {
            bytes.extend(data);
            Ok(bytes)
        })
        .await
        .unwrap();
    assert!(response.ends_with(b"preview"));
    target.await.unwrap();
    server.abort();
}

#[tokio::test]
async fn create_sends_versioned_vm_policy_without_overriding_workload_template() {
    let creation = Arc::new(AtomicBool::new(false));
    let (rpc, server) = fixture_with_creation(Some(creation.clone())).await;
    let remote = super::session::Remote::new(rpc.config.clone(), "system-test".into(), None);
    let result = remote.admit(rpc.context.clone()).await;
    server.abort();
    result.expect("strict adapter must accept the encoded creation policy");
    assert!(creation.load(Ordering::SeqCst));
}
