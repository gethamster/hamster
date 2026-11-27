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
        Self::start_service(Gateway(code)).await
    }

    async fn start_service<G>(gateway: G) -> Self
    where
        G: tonic::server::NamedService
            + tower::Service<
                http::Request<tonic::body::Body>,
                Response = http::Response<tonic::body::Body>,
                Error = std::convert::Infallible,
            > + Clone
            + Send
            + Sync
            + 'static,
        G::Future: Send + 'static,
    {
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
        Self {
            adapter,
            authority: Authority {
                runtime: Runtime::Docker,
                actor: "actor".into(),
                organization: "org".into(),
                conversation: "conversation".into(),
                size: Default::default(),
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

// Protocol-only fixture: these tests prove adapter RPC behavior, not gateway
// receipt durability or native backend cancellation acknowledgement.
mod admission {
    use super::*;
    use prost::Message;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, PartialEq, Message)]
    struct CreateRequest {
        #[prost(bytes = "vec", optional, tag = "1")]
        spec: Option<Vec<u8>>,
        #[prost(string, tag = "2")]
        name: String,
        #[prost(string, tag = "6")]
        template: String,
        #[prost(message, optional, tag = "7")]
        workspace: Option<wire::Workspace>,
        #[prost(string, tag = "8")]
        request_id: String,
    }
    #[derive(Clone, PartialEq, Message)]
    struct Envelope {
        #[prost(message, optional, tag = "1")]
        sandbox: Option<Placed>,
    }
    #[derive(Clone, PartialEq, Message)]
    struct Placed {
        #[prost(message, optional, tag = "1")]
        metadata: Option<wire::Meta>,
        #[prost(message, optional, tag = "3")]
        status: Option<Phase>,
    }
    #[derive(Clone, PartialEq, Message)]
    struct Phase {
        #[prost(int32, tag = "6")]
        phase: i32,
    }
    #[derive(Clone)]
    struct Boundary {
        response: Envelope,
        lookup: Envelope,
        lookup_sequence: Vec<Envelope>,
        lose_first: bool,
        stop_refused: bool,
        creates: Arc<Mutex<Vec<CreateRequest>>>,
        lookups: Arc<Mutex<Vec<wire::Get>>>,
    }
    impl Boundary {
        fn new(id: &str, name: &str, phase: Option<i32>) -> Self {
            let response = Envelope {
                sandbox: Some(Placed {
                    metadata: Some(wire::Meta {
                        id: id.into(),
                        name: name.into(),
                        ..Default::default()
                    }),
                    status: phase.map(|phase| Phase { phase }),
                }),
            };
            Self {
                lookup: response.clone(),
                lookup_sequence: vec![],
                response,
                lose_first: false,
                stop_refused: false,
                creates: Default::default(),
                lookups: Default::default(),
            }
        }
    }
    impl tonic::server::NamedService for Boundary {
        const NAME: &'static str = "openshell.v1.OpenShell";
    }
    impl tower::Service<http::Request<tonic::body::Body>> for Boundary {
        type Response = http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
            let path = request.uri().path().to_owned();
            let state = self.clone();
            Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                match path.as_str() {
                    "/openshell.v1.OpenShell/CreateSandbox" => {
                        Ok(grpc.unary(CreateRpc(state), request).await)
                    }
                    "/openshell.v1.OpenShell/GetSandbox" => {
                        Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                            .unary(LookupRpc(state), request)
                            .await)
                    }
                    "/openshell.v1.OpenShell/StopSandbox" if state.stop_refused => {
                        Ok(Status::failed_precondition("sandbox is already Starting").into_http())
                    }
                    other => panic!("unexpected admission call {other}"),
                }
            })
        }
    }
    struct CreateRpc(Boundary);
    impl tonic::server::UnaryService<CreateRequest> for CreateRpc {
        type Response = Envelope;
        type Future = Pin<Box<dyn Future<Output = Result<Response<Envelope>, Status>> + Send>>;
        fn call(&mut self, request: Request<CreateRequest>) -> Self::Future {
            let state = self.0.clone();
            Box::pin(async move {
                let first = {
                    let mut creates = state.creates.lock().unwrap();
                    creates.push(request.into_inner());
                    creates.len() == 1
                };
                if state.lose_first && first {
                    return Err(Status::unavailable("response lost after create"));
                }
                let mut response = Response::new(state.response);
                response.metadata_mut().insert(
                    "x-system-start-image",
                    r#"{"source":"operator"}"#.parse().unwrap(),
                );
                if state.lose_first {
                    response
                        .metadata_mut()
                        .insert("openshell-replayed", "true".parse().unwrap());
                }
                Ok(response)
            })
        }
    }
    struct LookupRpc(Boundary);
    impl tonic::server::UnaryService<wire::Get> for LookupRpc {
        type Response = Envelope;
        type Future = Pin<Box<dyn Future<Output = Result<Response<Envelope>, Status>> + Send>>;
        fn call(&mut self, request: Request<wire::Get>) -> Self::Future {
            let mut lookups = self.0.lookups.lock().unwrap();
            let response = self
                .0
                .lookup_sequence
                .get(lookups.len())
                .or_else(|| self.0.lookup_sequence.last())
                .unwrap_or(&self.0.lookup)
                .clone();
            lookups.push(request.into_inner());
            Box::pin(async move { Ok(Response::new(response)) })
        }
    }
    fn spec(policy: &system_sandbox_placement_policy::SandboxPolicy) -> Create<'_> {
        Create {
            request_id: Some("348a37f6-8f1f-4bc1-9ba8-5bc196743ede"),
            name: "target",
            template: "team-workspace",
            policy,
            providers: &[],
            command: &["/bin/sh", "-c", "true"],
        }
    }
    const ID: &str = "9448d4ea-e0a3-4e71-810d-df276125b7db";

    #[tokio::test]
    async fn admits_pending_failed_deleting_and_missing_status_without_readiness_lookup() {
        let policy = system_sandbox_placement_policy::SandboxPolicy::default();
        for phase in [Some(0), Some(1), Some(3), Some(4), None] {
            let boundary = Boundary::new(ID, "target", phase);
            let f = Fixture::start_service(boundary.clone()).await;
            let admitted = f
                .adapter
                .admit_create(&f.authority, &spec(&policy))
                .await
                .unwrap();
            assert_eq!(admitted.sandbox_id, ID);
            assert_eq!(
                admitted.start_image,
                Some(serde_json::json!({"source":"operator"}))
            );
            assert_eq!(boundary.creates.lock().unwrap().len(), 1);
            assert!(boundary.lookups.lock().unwrap().is_empty());
            f.server.abort();
        }
    }

    #[tokio::test]
    async fn admission_rejects_missing_uuid_metadata_and_mismatched_name() {
        let policy = system_sandbox_placement_policy::SandboxPolicy::default();
        let mut missing = Boundary::new(ID, "target", None);
        missing.response.sandbox.as_mut().unwrap().metadata = None;
        let mut no_sandbox = Boundary::new(ID, "target", None);
        no_sandbox.response.sandbox = None;
        for boundary in [
            Boundary::new("", "target", None),
            Boundary::new("not-a-uuid", "target", None),
            Boundary::new(ID, "other", None),
            missing,
            no_sandbox,
        ] {
            let f = Fixture::start_service(boundary.clone()).await;
            assert!(
                f.adapter
                    .admit_create(&f.authority, &spec(&policy))
                    .await
                    .is_err()
            );
            assert!(boundary.lookups.lock().unwrap().is_empty());
            f.server.abort();
        }
    }

    #[tokio::test]
    async fn lost_create_response_replays_exact_rpc_request_without_lookup() {
        let policy = system_sandbox_placement_policy::SandboxPolicy::default();
        let providers = vec!["first".into(), "second".into()];
        let mut request = spec(&policy);
        request.providers = &providers;
        let mut boundary = Boundary::new(ID, "target", Some(3));
        boundary.lose_first = true;
        let f = Fixture::start_service(boundary.clone()).await;
        assert!(
            f.adapter
                .admit_create(&f.authority, &request)
                .await
                .is_err()
        );
        let admitted = f
            .adapter
            .admit_create(&f.authority, &request)
            .await
            .unwrap();
        assert_eq!(admitted.start_image, None);
        assert_eq!(admitted.sandbox_id, ID);
        let creates = boundary.creates.lock().unwrap();
        assert_eq!(creates.len(), 2);
        assert_eq!(creates[0].encode_to_vec(), creates[1].encode_to_vec());
        assert_eq!(creates[0].request_id, request.request_id.unwrap());
        assert_eq!(creates[0].name, request.name);
        assert_eq!(creates[0].template, request.template);
        assert!(!creates[0].spec.as_ref().unwrap().is_empty());
        assert!(boundary.lookups.lock().unwrap().is_empty());
        f.server.abort();
    }

    #[tokio::test]
    async fn ordinary_create_wrappers_require_ready_exact_uuid() {
        let policy = system_sandbox_placement_policy::SandboxPolicy::default();
        for report in [false, true] {
            for (lookup_id, phase, succeeds) in [
                (ID, 2, true),
                (ID, 3, false),
                (ID, 4, false),
                ("replacement-id", 2, false),
            ] {
                let mut boundary = Boundary::new(ID, "target", Some(1));
                boundary.lookup = Boundary::new(lookup_id, "target", Some(phase)).response;
                let f = Fixture::start_service(boundary.clone()).await;
                let result = if report {
                    f.adapter
                        .create_with_start_image(&f.authority, &spec(&policy))
                        .await
                        .map(|v| v.0)
                } else {
                    f.adapter.create(&f.authority, &spec(&policy)).await
                };
                assert_eq!(result.is_ok(), succeeds);
                if let Ok(sandbox) = result {
                    assert_eq!(sandbox.id, ID);
                    assert_eq!(sandbox.phase, super::super::placement::Phase::Ready);
                }
                assert_eq!(boundary.lookups.lock().unwrap().len(), 1);
                f.server.abort();
            }
        }
    }

    #[tokio::test]
    async fn an_admitted_provisioning_sandbox_waits_without_another_start() {
        let mut boundary = Boundary::new(ID, "target", Some(1));
        boundary.lookup_sequence = vec![
            boundary.lookup.clone(),
            Boundary::new(ID, "target", Some(2)).response,
        ];
        let f = Fixture::start_service(boundary.clone()).await;
        f.adapter.start(&f.authority, "target", ID).await.unwrap();
        assert_eq!(boundary.lookups.lock().unwrap().len(), 2);
        assert!(boundary.creates.lock().unwrap().is_empty());
        f.server.abort();
    }

    #[tokio::test]
    async fn an_automatic_restart_racing_a_failed_observation_keeps_its_identity() {
        let mut boundary = Boundary::new(ID, "target", Some(3));
        boundary.stop_refused = true;
        boundary.lookup_sequence = vec![
            boundary.lookup.clone(),
            Boundary::new(ID, "target", Some(8)).response,
            Boundary::new(ID, "target", Some(8)).response,
            Boundary::new(ID, "target", Some(2)).response,
        ];
        let f = Fixture::start_service(boundary.clone()).await;
        f.adapter.start(&f.authority, "target", ID).await.unwrap();
        assert_eq!(boundary.lookups.lock().unwrap().len(), 4);
        assert!(boundary.creates.lock().unwrap().is_empty());
        f.server.abort();
    }

    #[tokio::test]
    async fn provisioning_cannot_resume_under_a_different_sandbox_identity() {
        let mut boundary = Boundary::new(ID, "target", Some(1));
        boundary.lookup_sequence = vec![
            boundary.lookup.clone(),
            Boundary::new("replacement-id", "target", Some(2)).response,
        ];
        let f = Fixture::start_service(boundary.clone()).await;
        let error = f
            .adapter
            .start(&f.authority, "target", ID)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("identity changed"), "{error:#}");
        assert_eq!(boundary.lookups.lock().unwrap().len(), 2);
        f.server.abort();
    }

    #[tokio::test]
    async fn sandbox_without_status_remains_present() {
        let boundary = Boundary::new(ID, "target", None);
        let f = Fixture::start_service(boundary).await;
        let sandbox = f
            .adapter
            .sandbox(&f.authority, "target")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sandbox.id, ID);
        assert_eq!(sandbox.phase, super::super::placement::Phase::Other);
        f.server.abort();
    }
}
