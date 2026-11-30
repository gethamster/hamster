//! The cleanup mutation retains the journal's identity at the access boundary.
use super::{
    placement::{Authority, Placement},
    sandbox_access::SandboxAccess,
};
use crate::openshell::{runtime::Runtime, wire};
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};
use tonic::{Request, Response, Status};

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
            Ok(match path.as_str() {
                "/openshell.v1.OpenShell/GetSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Get, request)
                        .await
                }
                "/openshell.v1.OpenShell/DeleteSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Delete, request)
                        .await
                }
                _ => panic!("unexpected RPC {path}"),
            })
        })
    }
}
struct Get;
impl tonic::server::UnaryService<wire::Get> for Get {
    type Response = wire::SandboxResponse;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Self::Response>, Status>> + Send>>;
    fn call(&mut self, request: Request<wire::Get>) -> Self::Future {
        Box::pin(async move {
            // The gateway hides a sandbox the caller may no longer reach as missing.
            if request.get_ref().name == "hidden" {
                return Err(Status::not_found("sandbox not found"));
            }
            assert_eq!(request.get_ref().name, "target");
            Ok(Response::new(wire::SandboxResponse {
                sandbox: Some(wire::Sandbox {
                    metadata: Some(wire::Meta {
                        name: "target".into(),
                        id: "target-id".into(),
                        ..Default::default()
                    }),
                    status: Some(wire::Status {
                        phase: 4,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            }))
        })
    }
}
struct Delete;
impl tonic::server::UnaryService<wire::Delete> for Delete {
    type Response = wire::Deleted;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Self::Response>, Status>> + Send>>;
    fn call(&mut self, request: Request<wire::Delete>) -> Self::Future {
        Box::pin(async move {
            assert_eq!(
                request.metadata().get("x-openshell-runtime").unwrap(),
                "docker"
            );
            assert_eq!(
                request.metadata().get("x-openshell-sandbox-id").unwrap(),
                "target-id"
            );
            assert_eq!(
                request.metadata().get("x-studio-operation-id").unwrap(),
                REQUEST_ID
            );
            assert_eq!(request.get_ref().request_id, REQUEST_ID);
            assert_eq!(request.get_ref().name, "target");
            assert!(request.get_ref().allow_missing);
            Err(Status::failed_precondition("REQUEST_OUTCOME_UNCERTAIN"))
        })
    }
}
const REQUEST_ID: &str = "ab75b0b3-e354-45f8-b88e-e1f9140d6358";

async fn adapter() -> (
    SandboxAccess,
    system_identity::test_util::IdentityFixture,
    tokio::task::JoinHandle<()>,
) {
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
    (adapter, identity, server)
}

fn authority() -> Authority {
    Authority {
        runtime: Runtime::Docker,
        actor: "actor".into(),
        organization: "org".into(),
        conversation: "conversation".into(),
        size: Default::default(),
    }
}

#[tokio::test]
async fn delete_preserves_request_identity_and_received_status() {
    let (adapter, _identity, server) = adapter().await;
    let authority = authority();
    let error = adapter
        .delete_with_request(&authority, "target", "target-id", REQUEST_ID)
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<Status>().unwrap().code(),
        tonic::Code::FailedPrecondition
    );
    server.abort();
}

/// A sandbox the gateway no longer shows the owner (an archived project's, once its
/// access is gone) is stopped and released without any call that names its identity.
#[tokio::test]
async fn a_sandbox_the_gateway_no_longer_shows_converges_without_retrying() {
    let (adapter, _identity, server) = adapter().await;
    let authority = authority();
    let stopped = adapter
        .stop(&authority, "hidden", "hidden-id")
        .await
        .unwrap();
    assert_eq!(stopped.phase, super::placement::Phase::Stopped);
    adapter
        .release_absent_providers(&authority, "hidden", "hidden-id", &[], None)
        .await
        .unwrap();
    adapter
        .delete(&authority, "hidden", "hidden-id")
        .await
        .unwrap();
    server.abort();
}
