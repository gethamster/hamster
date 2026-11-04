//! The owner adapter must export before the source main completes.
use super::placement::{Authority, Placement};
use super::sandbox_access::SandboxAccess;
use crate::openshell::{runtime::Runtime, wire};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tonic::{Request, Response, Status};

const ARCHIVE: &[u8] = b"verified-workspace-archive";
type Calls = Arc<Mutex<Vec<(String, String, Vec<String>, Vec<u8>)>>>;
#[derive(Clone)]
struct Gateway(Calls);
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
        let calls = self.0.clone();
        Box::pin(async move {
            Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                .streaming(Exec(calls), request)
                .await)
        })
    }
}
struct Exec(Calls);
impl tonic::server::StreamingService<wire::Input> for Exec {
    type Response = wire::Event;
    type ResponseStream = Pin<Box<dyn futures::Stream<Item = Result<wire::Event, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::Input>>) -> Self::Future {
        let calls = self.0.clone();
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
            if start.sandbox == "source"
                && start.command.get(1).map(String::as_str) != Some("quiesce-export")
            {
                return Err(Status::failed_precondition("source main completed"));
            }
            let (sender, receiver) = tokio::sync::mpsc::channel(2);
            tokio::spawn(async move {
                let mut stdin = Vec::new();
                while let Some(frame) = input.message().await.unwrap() {
                    if let Some(wire::input::Payload::Stdin(bytes)) = frame.payload {
                        stdin.extend(bytes);
                    }
                }
                let output = if start.command.get(1).map(String::as_str) == Some("import") {
                    vec![]
                } else {
                    ARCHIVE.to_vec()
                };
                calls
                    .lock()
                    .unwrap()
                    .push((runtime, start.sandbox, start.command, stdin));
                for payload in [
                    wire::event::Payload::Stdout(wire::Bytes { data: output }),
                    wire::event::Payload::Exit(wire::Exit { exit_code: 0 }),
                ] {
                    let _ = sender
                        .send(Ok(wire::Event {
                            payload: Some(payload),
                        }))
                        .await;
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
    let gateway = Gateway(calls.clone());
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
    assert_eq!(
        (
            calls[0].0.as_str(),
            calls[0].1.as_str(),
            calls[0].2[1].as_str()
        ),
        ("standard", "source", "quiesce-export")
    );
    assert_eq!(
        (
            calls[1].0.as_str(),
            calls[1].1.as_str(),
            calls[1].2[1].as_str()
        ),
        ("docker", "target", "import")
    );
    assert_eq!(calls[1].3, ARCHIVE);
    assert_eq!(
        (
            calls[2].0.as_str(),
            calls[2].1.as_str(),
            calls[2].2[1].as_str()
        ),
        ("docker", "target", "export")
    );
    server.abort();
}
