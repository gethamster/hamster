//! The owner adapter must export before the source main completes.
use super::placement::{Authority, Placement};
use super::sandbox_access::{STAGING_PART, SandboxAccess, source_export_command};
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
/// The provider ends an exec whose unread stdin passes this.
const PROVIDER_STDIN_LIMIT: usize = 4 * 1024 * 1024;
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
    /// Bytes every export returns instead of [`ARCHIVE`].
    archive: Option<usize>,
    /// How long the target takes to store one acknowledged block.
    block_delay: std::time::Duration,
    /// The target's staged archive.
    staged: Arc<Mutex<Vec<u8>>>,
    /// The most stdin the target held unread at once.
    unread: Arc<AtomicUsize>,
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
type Events = tokio::sync::mpsc::Sender<Result<wire::Event, Status>>;
fn stdout(data: Vec<u8>) -> Result<wire::Event, Status> {
    Ok(wire::Event {
        payload: Some(wire::event::Payload::Stdout(wire::Bytes { data })),
    })
}
fn exit(exit_code: i32) -> Result<wire::Event, Status> {
    Ok(wire::Event {
        payload: Some(wire::event::Payload::Exit(wire::Exit { exit_code })),
    })
}
/// The target's staging script behind the provider's exec: the provider takes
/// stdin as fast as it arrives and ends the exec once too much of it is unread,
/// while the script stores and acknowledges one block at a time.
async fn stage(
    gateway: Gateway,
    start: &wire::Exec,
    mut input: tonic::Streaming<wire::Input>,
    sender: Events,
) -> Vec<u8> {
    let block: usize = start.command[5].parse().unwrap();
    if start.command[6] == "new" {
        gateway.staged.lock().unwrap().clear();
    }
    let (frames, mut arrived) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let reader = tokio::spawn(async move {
        while let Some(frame) = input.message().await.unwrap() {
            if let Some(wire::input::Payload::Stdin(bytes)) = frame.payload {
                assert!(bytes.len() <= 65536, "relay frame exceeds 64 KiB");
                if frames.send(bytes).is_err() {
                    return;
                }
            }
        }
    });
    let mut received = Vec::new();
    let mut unread = Vec::new();
    let mut open = true;
    while open || !unread.is_empty() {
        while open && unread.len() < block {
            match arrived.recv().await {
                Some(frame) => unread.extend(frame),
                None => open = false,
            }
        }
        // Whatever else has arrived is waiting in the provider's buffer.
        while let Ok(frame) = arrived.try_recv() {
            unread.extend(frame);
        }
        gateway.unread.fetch_max(unread.len(), Ordering::SeqCst);
        if unread.len() > PROVIDER_STDIN_LIMIT {
            reader.abort();
            let _ = sender.send(exit(74)).await;
            return received;
        }
        let stored: Vec<u8> = unread.drain(..block.min(unread.len())).collect();
        if stored.is_empty() {
            break;
        }
        tokio::time::sleep(gateway.block_delay).await;
        gateway.staged.lock().unwrap().extend(&stored);
        let acknowledgement = format!("{}\n", stored.len()).into_bytes();
        received.extend(stored);
        if sender.send(stdout(acknowledgement)).await.is_err() {
            return received;
        }
    }
    let _ = sender.send(exit(0)).await;
    received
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
            let staging = start.command.get(3).map(String::as_str) == Some("stage");
            let importing = start.command.get(3).map(String::as_str) == Some("import");
            if gateway.refuse_import && staging {
                return Err(Status::resource_exhausted("target exec admission refused"));
            }
            if gateway.stop_import && staging {
                drop(input);
                return Ok(Response::new(Box::pin(futures::stream::iter([
                    stdout(vec![]),
                    Err(Status::resource_exhausted("admitted importer stopped")),
                ])) as Self::ResponseStream));
            }
            let (sender, receiver) = tokio::sync::mpsc::channel(2);
            tokio::spawn(async move {
                let is_source = start.sandbox == "source";
                if staging && gateway.overflow_import {
                    // Output that is no acknowledgement.
                    for _ in 0..32 {
                        if sender.send(stdout(vec![b'x'; 65536])).await.is_err() {
                            return;
                        }
                    }
                }
                if staging {
                    let stdin = stage(gateway, &start, input, sender).await;
                    calls
                        .lock()
                        .unwrap()
                        .push((runtime, start.sandbox, start.command, stdin));
                    return;
                }
                while input.message().await.unwrap().is_some() {}
                if importing && gateway.late_import_error {
                    // The importer writes past the output limit, then explains
                    // its failure and exits.
                    for _ in 0..32 {
                        let _ = sender.send(stdout(vec![b'x'; 65536])).await;
                    }
                    let mut stderr = b"archive header rejected: ".to_vec();
                    stderr.extend(vec![b'x'; 8192]);
                    stderr.extend_from_slice(b"discarded stderr tail");
                    let _ = sender
                        .send(Ok(wire::Event {
                            payload: Some(wire::event::Payload::Stderr(wire::Bytes {
                                data: stderr,
                            })),
                        }))
                        .await;
                    let _ = sender.send(exit(23)).await;
                    return;
                }
                if importing {
                    let staged = gateway.staged.lock().unwrap().clone();
                    let complete = start.command[5] == staged.len().to_string();
                    calls
                        .lock()
                        .unwrap()
                        .push((runtime, start.sandbox, start.command, staged));
                    let _ = sender.send(exit(if complete { 0 } else { 1 })).await;
                    return;
                }
                let exit_code = if start.sandbox == "live-source" {
                    23
                } else {
                    0
                };
                calls
                    .lock()
                    .unwrap()
                    .push((runtime, start.sandbox, start.command, Vec::new()));
                if is_source
                    && (gateway.refuse_import || gateway.stop_import || gateway.overflow_import)
                {
                    for _ in 0..32 {
                        if sender.send(stdout(vec![b'x'; 65536])).await.is_err() {
                            return;
                        }
                        gateway.source_bytes.fetch_add(65536, Ordering::SeqCst);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                    if sender.send(exit(gateway.source_exit)).await.is_ok() {
                        gateway.source_terminal.store(true, Ordering::SeqCst);
                    }
                    return;
                }
                let archive = vec![b'x'; gateway.archive.unwrap_or(ARCHIVE.len())];
                for chunk in archive.chunks(65536) {
                    if sender.send(stdout(chunk.to_vec())).await.is_err() {
                        return;
                    }
                }
                let _ = sender.send(exit(exit_code)).await;
            });
            Ok(Response::new(Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async move { receiver.recv().await.map(|event| (event, receiver)) },
            )) as Self::ResponseStream))
        })
    }
}

/// A gateway on a local port and the adapter that reaches it.
async fn connect(
    gateway: Gateway,
) -> (
    SandboxAccess,
    tokio::task::JoinHandle<()>,
    system_identity::test_util::IdentityFixture,
) {
    let identity = system_identity::test_util::IdentityFixture::start().await;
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
    (adapter, server, identity)
}

async fn transfer(adapter: &SandboxAccess) -> anyhow::Result<()> {
    let source = Authority {
        runtime: Runtime::Standard,
        actor: "actor".into(),
        organization: "org".into(),
        conversation: "conversation".into(),
        size: Default::default(),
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
}

/// Foundry, 2026-11-11: the importer stored 5 MB a second, the source exported
/// 100 MB a second, and the provider ended every import of a 150 MB workspace
/// with exit 74 once 4 MiB of stdin was unread.
#[tokio::test]
async fn a_slow_target_never_holds_more_unread_archive_than_the_window() {
    let gateway = Gateway {
        archive: Some(12 * 1024 * 1024 + 7),
        block_delay: std::time::Duration::from_millis(2),
        ..Default::default()
    };
    let (unread, staged) = (gateway.unread.clone(), gateway.staged.clone());
    let (adapter, server, _identity) = connect(gateway).await;
    transfer(&adapter).await.unwrap();
    assert_eq!(staged.lock().unwrap().len(), 12 * 1024 * 1024 + 7);
    let unread = unread.load(Ordering::SeqCst);
    assert!(
        unread <= 1024 * 1024,
        "{unread} bytes were unread at once; the provider ends an exec at {PROVIDER_STDIN_LIMIT}"
    );
    server.abort();
}

/// Foundry's proxy refused the request that carried System's 249 MB archive at
/// 128 MiB. No request carries more than one part (96 MiB outside tests).
#[tokio::test]
async fn a_large_archive_is_staged_in_bounded_requests() {
    let size = STAGING_PART + 3 * 65536 + 1;
    let gateway = Gateway {
        archive: Some(size),
        ..Default::default()
    };
    let calls = gateway.calls.clone();
    let (adapter, server, _identity) = connect(gateway).await;
    transfer(&adapter).await.unwrap();
    let calls = calls.lock().unwrap();
    let parts: Vec<_> = calls
        .iter()
        .filter(|call| call.2.get(3).map(String::as_str) == Some("stage"))
        .collect();
    assert_eq!(
        parts
            .iter()
            .map(|part| part.2[6].as_str())
            .collect::<Vec<_>>(),
        ["new", "append"]
    );
    assert_eq!(parts[0].3.len(), STAGING_PART);
    assert_eq!(parts[1].3.len(), 3 * 65536 + 1);
    let import = calls
        .iter()
        .find(|call| call.2.get(3).map(String::as_str) == Some("import"))
        .unwrap();
    assert_eq!(import.2[5], size.to_string());
    assert_eq!(import.3.len(), size);
    server.abort();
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
        size: Default::default(),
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
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        let source = calls.iter().find(|call| call.1 == "source").unwrap();
        assert_eq!(source.0, "standard");
        assert_eq!(source.2, source_export_command());
        let import = calls
            .iter()
            .find(|call| call.2.get(3).map(String::as_str) == Some("import"))
            .unwrap();
        assert_eq!((import.0.as_str(), import.1.as_str()), ("docker", "target"));
        assert_eq!(import.3, ARCHIVE);
        let export = calls
            .iter()
            .find(|call| call.1 == "target" && call.2.get(1).map(String::as_str) == Some("export"))
            .unwrap();
        assert_eq!(export.0, "docker");
    }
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
                size: Default::default(),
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
            size: Default::default(),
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

async fn admitted_import_failure(source_exit: i32) {
    let mut failures = Vec::new();
    for overflow in [false, true] {
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let gateway = Gateway {
            stop_import: !overflow,
            overflow_import: overflow,
            source_exit,
            ..Default::default()
        };
        let terminal = gateway.source_terminal.clone();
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
            size: Default::default(),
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
        let source_finished = terminal.load(Ordering::SeqCst);
        let count = bytes.load(Ordering::SeqCst);
        server.abort();
        let _ = server.await;
        if result.is_ok() || !source_finished || count != 2 * 1024 * 1024 {
            failures.push((overflow, source_exit, result, source_finished, count));
        }
    }
    assert!(
        failures.is_empty(),
        "admitted source was not drained: {failures:?}"
    );
}

#[tokio::test]
async fn admitted_import_failure_drains_source_before_returning() {
    admitted_import_failure(0).await;
}

#[tokio::test]
async fn admitted_import_failure_retains_source_drain_failure() {
    admitted_import_failure(23).await;
}

#[tokio::test]
async fn importer_stderr_survives_an_earlier_output_limit() {
    let gateway = Gateway {
        late_import_error: true,
        ..Default::default()
    };
    let (adapter, server, _identity) = connect(gateway).await;
    let detail = format!("{:#}", transfer(&adapter).await.unwrap_err());
    assert!(
        detail.contains("sandbox helper output exceeds limit"),
        "{detail}"
    );
    assert!(detail.contains("sandbox command exited 23"), "{detail}");
    assert!(detail.contains("archive header rejected"), "{detail}");
    assert!(!detail.contains("discarded stderr tail"), "{detail}");
    assert!(detail.len() < 1000, "stderr must remain bounded: {detail}");
    server.abort();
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
