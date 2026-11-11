//! The owner adapter must export before the source main completes.
use super::placement::{Authority, Placement};
use super::sandbox_access::{SandboxAccess, source_export_command};
use crate::openshell::{runtime::Runtime, wire};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};
use tonic::{Request, Response, Status};

const ARCHIVE: &[u8] = &[b'x'; 2 * 65536 + 1];
type Calls = Arc<Mutex<Vec<(String, String, Vec<String>, Vec<u8>)>>>;
#[derive(Clone, Default)]
struct Gateway {
    calls: Calls,
    refuse_import: bool,
    stop_import: bool,
    overflow_import: bool,
    late_import_error: bool,
    source_exit: i32,
    source_terminal: Arc<AtomicBool>,
    source_bytes: Arc<AtomicUsize>,
    target_terminal: Arc<AtomicBool>,
}
impl tonic::server::NamedService for Gateway {
    const NAME: &'static str = "openshell.v1.OpenShell";
}
impl tower::Service<http::Request<tonic::body::Body>> for Gateway {
    type Response = http::Response<tonic::body::Body>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        assert_eq!(
            request.uri().path(),
            "/openshell.v1.OpenShell/ExecSandboxInteractive"
        );
        let gateway = self.clone();
        Box::pin(async move {
            Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                .streaming(Exec(gateway), request)
                .await)
        })
    }
}
struct Exec(Gateway);
impl tonic::server::StreamingService<wire::Input> for Exec {
    type Response = wire::Event;
    type ResponseStream = Pin<Box<dyn futures::Stream<Item = Result<wire::Event, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::Input>>) -> Self::Future {
        let gateway = self.0.clone();
        let calls = gateway.calls.clone();
        Box::pin(async move {
            let runtime = request
                .metadata()
                .get("x-openshell-runtime")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            let mut input = request.into_inner();
            let Some(wire::input::Payload::Start(start)) =
                input.message().await?.and_then(|frame| frame.payload)
            else {
                return Err(Status::invalid_argument("start missing"));
            };
            // A source command after quiescence would no longer be admitted.
            if start.sandbox == "source" && start.command != source_export_command() {
                return Err(Status::failed_precondition("source main completed"));
            }
            if gateway.refuse_import && start.command.get(1).map(String::as_str) == Some("import") {
                return Err(Status::resource_exhausted("target exec admission refused"));
            }
            if gateway.stop_import && start.command.get(1).map(String::as_str) == Some("import") {
                drop(input);
                return Ok(Response::new(Box::pin(futures::stream::iter([
                    Ok(wire::Event {
                        payload: Some(wire::event::Payload::Stdout(wire::Bytes { data: vec![] })),
                    }),
                    Err(Status::resource_exhausted("admitted importer stopped")),
                ])) as Self::ResponseStream));
            }
            let (sender, receiver) = tokio::sync::mpsc::channel(2);
            tokio::spawn(async move {
                let is_source = start.sandbox == "source";
                // Import must have its response drained while source bytes arrive.
                if start.command.get(1).map(String::as_str) == Some("import") {
                    for _ in 0..32 {
                        if sender
                            .send(Ok(wire::Event {
                                payload: Some(if gateway.overflow_import {
                                    wire::event::Payload::Stdout(wire::Bytes {
                                        data: vec![b'x'; 65536],
                                    })
                                } else {
                                    wire::event::Payload::Stderr(wire::Bytes {
                                        data: vec![b'x'; 65536],
                                    })
                                }),
                            }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                let mut stdin = Vec::new();
                while let Some(frame) = input.message().await.unwrap() {
                    if let Some(wire::input::Payload::Stdin(bytes)) = frame.payload {
                        assert!(bytes.len() <= 65536, "relay frame exceeds 64 KiB");
                        stdin.extend(bytes);
                    }
                }
                if gateway.late_import_error
                    && start.command.get(1).map(String::as_str) == Some("import")
                {
                    // The stdout limit has already failed the relay. The importer
                    // reports its explanation only after its input closes.
                    let mut stderr = b"archive header rejected: ".to_vec();
                    stderr.extend(vec![b'x'; 8192]);
                    stderr.extend_from_slice(b"discarded stderr tail");
                    sender
                        .send(Ok(wire::Event {
                            payload: Some(wire::event::Payload::Stderr(wire::Bytes {
                                data: stderr,
                            })),
                        }))
                        .await
                        .unwrap();
                    sender
                        .send(Ok(wire::Event {
                            payload: Some(wire::event::Payload::Exit(wire::Exit { exit_code: 23 })),
                        }))
                        .await
                        .unwrap();
                    gateway.target_terminal.store(true, Ordering::SeqCst);
                    return;
                }
                let output = if start.command.get(1).map(String::as_str) == Some("import") {
                    vec![]
                } else {
                    ARCHIVE.to_vec()
                };
                let exit_code = if start.sandbox == "live-source" {
                    23
                } else {
                    0
                };
                calls
                    .lock()
                    .unwrap()
                    .push((runtime, start.sandbox, start.command, stdin));
                if is_source
                    && (gateway.refuse_import || gateway.stop_import || gateway.overflow_import)
                {
                    for _ in 0..32 {
                        if sender
                            .send(Ok(wire::Event {
                                payload: Some(wire::event::Payload::Stdout(wire::Bytes {
                                    data: vec![b'x'; 65536],
                                })),
                            }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        gateway.source_bytes.fetch_add(65536, Ordering::SeqCst);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                    if sender
                        .send(Ok(wire::Event {
                            payload: Some(wire::event::Payload::Exit(wire::Exit {
                                exit_code: gateway.source_exit,
                            })),
                        }))
                        .await
                        .is_ok()
                    {
                        gateway.source_terminal.store(true, Ordering::SeqCst);
                    }
                    return;
                }
                for payload in [
                    wire::event::Payload::Stdout(wire::Bytes { data: output }),
                    wire::event::Payload::Exit(wire::Exit { exit_code }),
                ] {
                    let _ = sender
                        .send(Ok(wire::Event {
                            payload: Some(payload),
                        }))
                        .await;
                }
                if !is_source {
                    gateway.target_terminal.store(true, Ordering::SeqCst);
                }
            });
            Ok(Response::new(Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async move { receiver.recv().await.map(|event| (event, receiver)) },
            )) as Self::ResponseStream))
        })
    }
}

#[tokio::test]
async fn owner_transfer_quiesces_and_exports_in_one_source_rpc() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let calls = Calls::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|(stream, _)| stream), listener))
    });
    let gateway = Gateway {
        calls: calls.clone(),
        ..Default::default()
    };
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(gateway)
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    let adapter = SandboxAccess::connect(
        format!("http://{address}"),
        "tenant".into(),
        identity.path.clone(),
        None,
    )
    .await
    .unwrap();
    let source = Authority {
        runtime: Runtime::Standard,
        actor: "actor".into(),
        organization: "org".into(),
        conversation: "conversation".into(),
    };
    let target = Authority {
        runtime: Runtime::Docker,
        ..source.clone()
    };
    adapter
        .transfer_workspace(
            &source,
            "source",
            "source-id",
            &target,
            "target",
            "target-id",
        )
        .await
        .unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    let source = calls.iter().find(|call| call.1 == "source").unwrap();
    assert_eq!(source.0, "standard");
    assert_eq!(source.2, source_export_command());
    let import = calls
        .iter()
        .find(|call| call.2.get(1).map(String::as_str) == Some("import"))
        .unwrap();
    assert_eq!((import.0.as_str(), import.1.as_str()), ("docker", "target"));
    assert_eq!(import.3, ARCHIVE);
    let export = calls
        .iter()
        .find(|call| call.1 == "target" && call.2.get(1).map(String::as_str) == Some("export"))
        .unwrap();
    assert_eq!(export.0, "docker");
    drop(calls);
    let config = crate::openshell::config::Config::transport(
        format!("http://{address}"),
        "tenant".into(),
        identity.path.clone(),
        None,
    )
    .unwrap();
    let rpc = crate::openshell::rpc::Rpc::connect(
        Arc::new(config),
        crate::openshell::config::Context {
            actor_id: "actor".into(),
            organization_id: "org".into(),
            conversation_id: "conversation".into(),
            project_id: String::new(),
            external_grant_id: None,
        },
    )
    .await
    .unwrap();
    let (stdin, mut events) = rpc
        .exec(wire::Exec {
            sandbox: "target".into(),
            command: vec!["/usr/local/bin/kata-workspace".into(), "export".into()],
            workspace_scope: rpc.scope(),
            request_id: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(stdin.max_capacity(), 8, "production RPC stdin queue bound");
    drop(stdin);
    while events.message().await.unwrap().is_some() {}
    server.abort();
}

#[tokio::test]
async fn workspace_preflight_rejects_failed_complete_export_without_quiescence() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let calls = Calls::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|(stream, _)| stream), listener))
    });
    let gateway = Gateway {
        calls: calls.clone(),
        ..Default::default()
    };
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(gateway)
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    let adapter = SandboxAccess::connect(
        format!("http://{address}"),
        "tenant".into(),
        identity.path.clone(),
        None,
    )
    .await
    .unwrap();
    adapter
        .preflight_workspace(
            &Authority {
                runtime: Runtime::Standard,
                actor: "actor".into(),
                organization: "org".into(),
                conversation: "conversation".into(),
            },
            "live-source",
            "source-id",
        )
        .await
        .unwrap_err();
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "live-source");
    assert_eq!(calls[0].2, vec!["/usr/local/bin/kata-workspace", "export"]);
    assert!(calls[0].3.is_empty());
    server.abort();
}

#[tokio::test]
async fn target_admission_refusal_drains_admitted_source_before_returning() {
    for source_exit in [0, 23] {
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let gateway = Gateway {
            refuse_import: true,
            source_exit,
            ..Default::default()
        };
        let terminal = gateway.source_terminal.clone();
        let bytes = gateway.source_bytes.clone();
        let calls = gateway.calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let incoming = futures::stream::unfold(listener, |listener| async move {
            Some((listener.accept().await.map(|(stream, _)| stream), listener))
        });
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(gateway)
                .serve_with_incoming(incoming)
                .await
                .unwrap();
        });
        let adapter = SandboxAccess::connect(
            format!("http://{address}"),
            "tenant".into(),
            identity.path.clone(),
            None,
        )
        .await
        .unwrap();
        let source = Authority {
            runtime: Runtime::Standard,
            actor: "actor".into(),
            organization: "org".into(),
            conversation: "conversation".into(),
        };
        let target = Authority {
            runtime: Runtime::Docker,
            ..source.clone()
        };
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            adapter.transfer_workspace(
                &source,
                "source",
                "source-id",
                &target,
                "target",
                "target-id",
            ),
        )
        .await
        .expect("setup failure must finish its source drain")
        .unwrap_err();
        assert!(super::backoff::refused_by_caller(&error));
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !terminal.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("source terminal event must be delivered");
        assert_eq!(bytes.load(Ordering::SeqCst), 2 * 1024 * 1024);
        assert_eq!(calls.lock().unwrap().len(), 1);
        server.abort();
        let _ = server.await;
    }
}

async fn admitted_import_failure(source_exit: i32, late_import_error: bool) {
    let mut failures = Vec::new();
    for overflow in [false, true] {
        if late_import_error && !overflow {
            continue;
        }
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let gateway = Gateway {
            stop_import: !overflow,
            overflow_import: overflow,
            late_import_error,
            source_exit,
            ..Default::default()
        };
        let terminal = gateway.source_terminal.clone();
        let target_terminal = gateway.target_terminal.clone();
        let bytes = gateway.source_bytes.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let incoming = futures::stream::unfold(listener, |listener| async move {
            Some((listener.accept().await.map(|(stream, _)| stream), listener))
        });
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(gateway)
                .serve_with_incoming(incoming)
                .await
                .unwrap();
        });
        let adapter = SandboxAccess::connect(
            format!("http://{address}"),
            "tenant".into(),
            identity.path.clone(),
            None,
        )
        .await
        .unwrap();
        let source = Authority {
            runtime: Runtime::Standard,
            actor: "actor".into(),
            organization: "org".into(),
            conversation: "conversation".into(),
        };
        let target = Authority {
            runtime: Runtime::Docker,
            ..source.clone()
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            adapter.transfer_workspace(
                &source,
                "source",
                "source-id",
                &target,
                "target",
                "target-id",
            ),
        )
        .await
        .expect("both admitted responses must finish under the fixture deadline");
        if late_import_error {
            let detail = format!("{:#}", result.as_ref().unwrap_err());
            assert!(
                detail.contains("sandbox helper output exceeds limit"),
                "{detail}"
            );
            assert!(detail.contains("archive header rejected"), "{detail}");
            assert!(!detail.contains("discarded stderr tail"), "{detail}");
            assert!(detail.len() < 1000, "stderr must remain bounded: {detail}");
        }
        let source_finished = terminal.load(Ordering::SeqCst);
        let count = bytes.load(Ordering::SeqCst);
        let target_finished = target_terminal.load(Ordering::SeqCst);
        server.abort();
        let _ = server.await;
        if result.is_ok()
            || !source_finished
            || count != 2 * 1024 * 1024
            || (overflow && !target_finished)
        {
            failures.push((
                overflow,
                source_exit,
                result,
                source_finished,
                count,
                target_finished,
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "admitted source was not drained: {failures:?}"
    );
}

#[tokio::test]
async fn admitted_import_failure_drains_source_before_returning() {
    admitted_import_failure(0, false).await;
}

#[tokio::test]
async fn admitted_import_failure_retains_source_drain_failure() {
    admitted_import_failure(23, false).await;
}

#[tokio::test]
async fn importer_stderr_survives_an_earlier_relay_failure() {
    admitted_import_failure(23, true).await;
}

#[test]
fn transfer_failure_precedes_recovery_without_losing_classification() {
    let transfer = crate::openshell::rpc::status_error(
        "import failed: archive header rejected",
        &Status::resource_exhausted("admitted importer stopped"),
    );
    let original = format!("{transfer:#}");
    let recovery = anyhow::anyhow!("{}", "source is still Starting ".repeat(30));
    let error = super::promotion::transfer_recovery_error(transfer, recovery);
    let detail = format!("{error:#}");
    assert!(detail.starts_with(&original), "{detail}");
    assert!(
        detail
            .chars()
            .take(300)
            .collect::<String>()
            .contains("archive header rejected")
    );
    assert!(detail.contains("source recovery pending: source is still Starting"));
    assert!(super::backoff::refused_by_caller(&error));
    assert_eq!(super::backoff::failure_class(&error), "capacity");
    assert_eq!(
        error.downcast_ref::<Status>().unwrap().code(),
        tonic::Code::ResourceExhausted
    );
}
