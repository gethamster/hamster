//! A gateway refusal keeps the gateway's explanation, and every OpenShell call reports
//! it in one shape (`openshell::rpc::status_error`).
use super::{
    backoff,
    placement::{Authority, Create, Placement},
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

/// Refuses lookups and creates with its code; streams part of an exec, then refuses it.
#[derive(Clone)]
struct Gateway(tonic::Code);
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
        let code = self.0;
        Box::pin(async move {
            match path.as_str() {
                "/openshell.v1.OpenShell/ExecSandboxInteractive" => {
                    Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .streaming(Exec, request)
                        .await)
                }
                "/openshell.v1.OpenShell/GetSandbox" | "/openshell.v1.OpenShell/CreateSandbox" => {
                    Ok(Status::new(code, REFUSAL).into_http())
                }
                other => panic!("unexpected call {other}"),
            }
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

struct Fixture {
    adapter: SandboxAccess,
    authority: Authority,
    server: tokio::task::JoinHandle<()>,
    _identity: system_identity::test_util::IdentityFixture,
}

impl Fixture {
    async fn start(code: tonic::Code) -> Self {
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let incoming = futures::stream::unfold(listener, |listener| async move {
            Some((listener.accept().await.map(|(stream, _)| stream), listener))
        });
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(Gateway(code))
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
        Self {
            adapter,
            authority: Authority {
                runtime: Runtime::Docker,
                actor: "actor".into(),
                organization: "org".into(),
                conversation: "conversation".into(),
            },
            server,
            _identity: identity,
        }
    }
}

#[tokio::test]
async fn exec_stream_errors_keep_the_gateway_message() {
    let f = Fixture::start(tonic::Code::ResourceExhausted).await;
    let error = f
        .adapter
        .capture(&f.authority, "target", "target-id", vec!["true".into()])
        .await
        .unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains(REFUSAL), "{text}");
    f.server.abort();
}

/// A lookup or create the gateway refused reads like any other OpenShell refusal: an
/// admission limit is the caller side's and retried, a permission refusal is permanent,
/// and both keep the gateway's explanation.
#[tokio::test]
async fn lookup_and_create_refusals_are_classified_like_every_other_call() {
    let policy = system_sandbox_placement_policy::SandboxPolicy::default();
    for (code, caller, permanent) in [
        (tonic::Code::ResourceExhausted, true, false),
        (tonic::Code::PermissionDenied, false, true),
    ] {
        let f = Fixture::start(code).await;
        let lookup = f.adapter.sandbox(&f.authority, "target").await.unwrap_err();
        let create = f
            .adapter
            .create(
                &f.authority,
                &Create {
                    request_id: None,
                    name: "target",
                    template: "",
                    policy: &policy,
                    providers: &[],
                    command: &["true"],
                },
            )
            .await
            .unwrap_err();
        for (call, error) in [("lookup", lookup), ("create", create)] {
            let text = format!("{error:#}");
            assert!(text.contains(REFUSAL), "{call} {code:?}: {text}");
            assert_eq!(
                backoff::refused_by_caller(&error),
                caller,
                "{call} {code:?}: {text}"
            );
            assert_eq!(
                backoff::permanent(&error),
                permanent,
                "{call} {code:?}: {text}"
            );
        }
        f.server.abort();
    }
}
