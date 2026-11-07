//! An exec stream refused mid-flight keeps the gateway's explanation.
use super::{
    placement::{Authority, Placement},
    sandbox_access::SandboxAccess,
};
use crate::openshell::{runtime::Runtime, wire};
use futures::Stream;
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};
use tonic::{Request, Response, Status};

const REFUSAL: &str = "caller has reached the durable mutation admission limit; unresolved requests require reconciliation";

#[derive(Clone)]
struct Gateway;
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
        let path = request.uri().path().to_owned();
        Box::pin(async move {
            assert_eq!(path, "/openshell.v1.OpenShell/ExecSandboxInteractive");
            Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                .streaming(Exec, request)
                .await)
        })
    }
}
struct Exec;
impl tonic::server::StreamingService<wire::Input> for Exec {
    type Response = wire::Event;
    type ResponseStream = Pin<Box<dyn Stream<Item = Result<wire::Event, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, _: Request<tonic::Streaming<wire::Input>>) -> Self::Future {
        Box::pin(async move {
            let events: Self::ResponseStream = Box::pin(futures::stream::iter([
                Ok(wire::Event {
                    payload: Some(wire::event::Payload::Stdout(wire::Bytes {
                        data: b"partial".to_vec(),
                    })),
                }),
                Err(Status::resource_exhausted(REFUSAL)),
            ]));
            Ok(Response::new(events))
        })
    }
}

#[tokio::test]
async fn exec_stream_errors_keep_the_gateway_message() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|(stream, _)| stream), listener))
    });
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(Gateway)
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
    let authority = Authority {
        runtime: Runtime::Docker,
        actor: "actor".into(),
        organization: "org".into(),
        conversation: "conversation".into(),
    };
    let error = adapter
        .capture(&authority, "target", "target-id", vec!["true".into()])
        .await
        .unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains(REFUSAL), "{text}");
    server.abort();
}
