use super::{Remote, wire};
use crate::openshell::config::{Config, Context};
use std::{
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
};
use tonic::{Request, Response, Status};

const ID: &str = "00000000-0000-4000-8000-000000000099";
const FOREIGN: &str = "00000000-0000-4000-8000-000000000088";
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    BoundRead,
    TransientReads,
    ReadDenied,
    CreateCollision,
    IdempotentCreation,
    Failed,
    Pending,
    UnknownOnce,
    Replacement,
    DeleteFailureOnce,
    ExistingFailed,
    SeedFailure,
    ExistingSeedFailure,
}
struct State {
    mode: Mode,
    seed_failure: AtomicBool,
    policy_failure: AtomicBool,
    sandbox: Mutex<Option<wire::Sandbox>>,
    creates: AtomicUsize,
    deletes: AtomicUsize,
    calls: AtomicUsize,
    polls: AtomicUsize,
    request_ids: Mutex<Vec<String>>,
    delete_ids: Mutex<Vec<Option<String>>>,
}
fn sandbox(phase: i32) -> wire::Sandbox {
    wire::Sandbox {
        metadata: Some(wire::Meta {
            id: ID.into(),
            name: "system-test".into(),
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
            phase,
            current_policy_version: 1,
        }),
        provenance: Some(wire::Provenance {
            name: "system-agent".into(),
            resource_version: "1".into(),
        }),
    }
}
#[derive(Clone)]
struct Service(Arc<State>);
impl tonic::server::NamedService for Service {
    const NAME: &'static str = "openshell.v1.OpenShell";
}
impl tower::Service<http::Request<tonic::body::Body>> for Service {
    type Response = http::Response<tonic::body::Body>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, _: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        let state = self.0.clone();
        state.calls.fetch_add(1, Ordering::SeqCst);
        let method = request.uri().path().to_owned();
        if method.ends_with("/DeleteSandbox") {
            state.delete_ids.lock().unwrap().push(
                request
                    .headers()
                    .get("x-openshell-sandbox-id")
                    .map(|value| value.to_str().unwrap().to_owned()),
            );
        }
        Box::pin(async move {
            Ok(match method.as_str() {
                "/openshell.v1.OpenShell/GetSandboxPolicyStatus" => {
                    if state.mode == Mode::TransientReads
                        && state.policy_failure.swap(false, Ordering::SeqCst)
                    {
                        return Ok(http::Response::builder()
                            .status(502)
                            .header("content-type", "application/json")
                            .body(tonic::body::Body::new(http_body_util::Full::new(
                                bytes::Bytes::from_static(b"upstream unavailable"),
                            )))
                            .unwrap());
                    }
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(wire::LoadedPolicy, request)
                        .await
                }
                "/openshell.v1.OpenShell/GetSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Get(state), request)
                        .await
                }
                "/openshell.v1.OpenShell/CreateSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Create(state), request)
                        .await
                }
                "/openshell.v1.OpenShell/DeleteSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Delete(state), request)
                        .await
                }
                "/openshell.v1.OpenShell/ExecSandboxInteractive" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .streaming(Exec(state), request)
                        .await
                }
                _ => panic!("unexpected fixture RPC: {method}"),
            })
        })
    }
}
struct Get(Arc<State>);
impl tonic::server::UnaryService<wire::Get> for Get {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Get>) -> Self::Future {
        if self.0.mode == Mode::BoundRead && self.0.creates.load(Ordering::SeqCst) == 0 {
            return std::future::ready(Err(Status::permission_denied(
                "sandbox name has no authorized creation binding",
            )));
        }
        if self.0.mode == Mode::ReadDenied {
            self.0.polls.fetch_add(1, Ordering::SeqCst);
            return std::future::ready(Err(Status::permission_denied("revoked")));
        }
        let mut slot = self.0.sandbox.lock().unwrap();
        // The real access proxy resolves expected UUID headers before forwarding
        // a lookup, so a guarded lookup cannot observe confirmed absence.
        if slot.is_none() && request.metadata().get("x-openshell-sandbox-id").is_some() {
            return std::future::ready(Err(Status::failed_precondition(
                "guarded lookup cannot resolve absent sandbox",
            )));
        }
        if slot.is_some() {
            let poll = self.0.polls.fetch_add(1, Ordering::SeqCst);
            if self.0.mode == Mode::TransientReads && poll == 0 {
                return std::future::ready(Err(Status::unavailable("connection reset")));
            }
            if self.0.mode == Mode::Replacement && poll >= 1 {
                slot.as_mut().unwrap().metadata.as_mut().unwrap().id = FOREIGN.into();
            }
        }
        std::future::ready(match slot.clone() {
            Some(value) => Ok(Response::new(wire::SandboxResponse {
                sandbox: Some(value),
            })),
            None => Err(Status::not_found("sandbox absent")),
        })
    }
}
struct Create(Arc<State>);
impl tonic::server::UnaryService<wire::Create> for Create {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Create>) -> Self::Future {
        let attempt = self.0.creates.fetch_add(1, Ordering::SeqCst);
        let request_id = request.into_inner().request_id;
        let original = {
            let mut ids = self.0.request_ids.lock().unwrap();
            let original = ids.first().cloned();
            ids.push(request_id.clone());
            original
        };
        if self.0.mode == Mode::CreateCollision {
            return std::future::ready(Err(Status::already_exists(
                "name belongs to another creation request",
            )));
        }
        if self.0.mode == Mode::IdempotentCreation
            && let Some(original) = original
        {
            return std::future::ready(if original == request_id {
                Ok(Response::new(wire::SandboxResponse {
                    sandbox: self.0.sandbox.lock().unwrap().clone(),
                }))
            } else {
                Err(Status::already_exists("name belongs to another request"))
            });
        }
        let phase = match self.0.mode {
            Mode::Pending => 1,
            Mode::BoundRead
            | Mode::TransientReads
            | Mode::IdempotentCreation
            | Mode::UnknownOnce
            | Mode::SeedFailure => 2,
            _ => 3,
        };
        let value = sandbox(phase);
        *self.0.sandbox.lock().unwrap() = Some(value.clone());
        std::future::ready(if self.0.mode == Mode::UnknownOnce && attempt == 0 {
            Err(Status::unavailable("reply lost after creation"))
        } else {
            Ok(Response::new(wire::SandboxResponse {
                sandbox: Some(value),
            }))
        })
    }
}
struct Delete(Arc<State>);
impl tonic::server::UnaryService<wire::Delete> for Delete {
    type Response = wire::Deleted;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, _: Request<wire::Delete>) -> Self::Future {
        let attempt = self.0.deletes.fetch_add(1, Ordering::SeqCst);
        if self.0.mode == Mode::DeleteFailureOnce && attempt == 0 {
            return std::future::ready(Err(Status::unavailable("cleanup failed")));
        }
        let removed = self.0.sandbox.lock().unwrap().take();
        std::future::ready(Ok(Response::new(wire::Deleted {
            outcome: 1,
            sandbox_id: removed
                .and_then(|s| s.metadata)
                .map(|m| m.id)
                .unwrap_or_default(),
        })))
    }
}
struct Exec(Arc<State>);
impl tonic::server::StreamingService<wire::Input> for Exec {
    type Response = wire::Event;
    type ResponseStream = Pin<Box<dyn futures::Stream<Item = Result<wire::Event, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::Input>>) -> Self::Future {
        let state = self.0.clone();
        Box::pin(async move {
            let mut input = request.into_inner();
            let first = input.message().await?.unwrap();
            let Some(wire::input::Payload::Start(start)) = first.payload else {
                panic!("start required")
            };
            let protocol = start.command == ["/usr/local/bin/kata-workspace", "protocol"];
            let target: Vec<String> = start
                .command
                .get(3)
                .and_then(|payload| serde_json::from_str(payload).ok())
                .unwrap_or_default();
            let exit = if protocol {
                0
            } else if state.seed_failure.load(Ordering::SeqCst) {
                1
            } else if target.get(1).is_some_and(|action| action == "read") {
                66
            } else {
                0
            };
            let (sender, receiver) = tokio::sync::mpsc::channel(4);
            tokio::spawn(async move {
                while input.message().await.unwrap().is_some() {}
                if protocol {
                    sender
                        .send(Ok(wire::Event {
                            payload: Some(wire::event::Payload::Stdout(wire::Bytes {
                                data: b"openshell-kata-workspace/1\n".to_vec(),
                            })),
                        }))
                        .await
                        .unwrap();
                }
                let _ = sender
                    .send(Ok(wire::Event {
                        payload: Some(wire::event::Payload::Exit(wire::Exit { exit_code: exit })),
                    }))
                    .await;
            });
            Ok(Response::new(Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async move { receiver.recv().await.map(|event| (event, receiver)) },
            )) as Self::ResponseStream))
        })
    }
}
struct Harness {
    state: Arc<State>,
    remote: Arc<Remote>,
    context: Context,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}
async fn harness(mode: Mode) -> Harness {
    let initial = match mode {
        Mode::ExistingFailed | Mode::CreateCollision => Some(sandbox(3)),
        Mode::ExistingSeedFailure => Some(sandbox(2)),
        _ => None,
    };
    let state = Arc::new(State {
        mode,
        seed_failure: AtomicBool::new(true),
        policy_failure: AtomicBool::new(true),
        sandbox: Mutex::new(initial),
        creates: AtomicUsize::new(0),
        deletes: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
        polls: AtomicUsize::new(0),
        request_ids: Mutex::new(Vec::new()),
        delete_ids: Mutex::new(Vec::new()),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|v| v.0), listener))
    });
    let service = Service(state.clone());
    let identity = crate::openshell::identity_fixture::IdentityFixture::start().await;
    let identity_file = identity.path.clone();
    let server = tokio::spawn(async move {
        let _identity = identity;
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    let mut config = Config::fixture();
    config.identity_file = identity_file;
    config.endpoint = format!("http://127.0.0.1:{port}");
    let context = Context {
        actor_id: "00000000-0000-4000-8000-000000000001".into(),
        organization_id: "00000000-0000-4000-8000-000000000002".into(),
        conversation_id: "00000000-0000-4000-8000-000000000003".into(),
        project_id: "chief".into(),
        external_grant_id: None,
    };
    let expected =
        matches!(mode, Mode::ExistingFailed | Mode::ExistingSeedFailure).then(|| ID.into());
    let remote = Arc::new(Remote::new(
        Arc::new(config),
        "system-test".into(),
        expected,
    ));
    Harness {
        state,
        remote,
        context,
        server,
    }
}
#[tokio::test]
async fn fresh_admission_creates_before_authority_requires_a_bound_lookup() {
    let h = harness(Mode::BoundRead).await;
    h.remote.admit(h.context.clone()).await.unwrap();
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 1);
    assert_eq!(h.remote.id().await.unwrap(), ID);
    h.remote.delete().await.unwrap();
    assert!(h.state.sandbox.lock().unwrap().is_none());
}
#[tokio::test]
async fn transient_read_failures_preserve_the_created_sandbox() {
    let h = harness(Mode::TransientReads).await;
    h.remote.admit(h.context.clone()).await.unwrap();
    assert_eq!(h.remote.id().await.unwrap(), ID);
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 1);
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert!(h.state.polls.load(Ordering::SeqCst) >= 2);
    assert!(!h.state.policy_failure.load(Ordering::SeqCst));
}
#[tokio::test]
async fn authorization_denial_is_not_retried() {
    let h = harness(Mode::ReadDenied).await;
    let rpc = crate::openshell::rpc::Rpc::connect(h.remote.config.clone(), h.context.clone())
        .await
        .unwrap();
    assert!(rpc.find("system-test").await.is_err());
    assert_eq!(h.state.polls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn conflicting_creation_never_adopts_or_deletes_an_existing_name() {
    let h = harness(Mode::CreateCollision).await;
    h.state
        .sandbox
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .metadata
        .as_mut()
        .unwrap()
        .id = FOREIGN.into();
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 1);
    assert_eq!(h.state.polls.load(Ordering::SeqCst), 0);
    assert!(h.remote.id().await.is_err());
    assert!(h.remote.delete().await.is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert_eq!(
        h.state
            .sandbox
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .metadata
            .as_ref()
            .unwrap()
            .id,
        FOREIGN
    );
}
#[tokio::test]
async fn fresh_handle_never_replays_old_success_or_deletes_a_committed_guest() {
    let h = harness(Mode::IdempotentCreation).await;
    h.state.seed_failure.store(false, Ordering::SeqCst);
    let first = crate::openshell::backend::test_handle(h.remote.clone());
    let options = serde_json::json!({"networkPolicy":"deny-all", "identity":h.context});
    first.use_session(Some(options.clone())).await.unwrap();
    h.state.seed_failure.store(true, Ordering::SeqCst);
    let fresh = Arc::new(Remote::new(
        h.remote.config.clone(),
        "system-test".into(),
        None,
    ));
    let second = crate::openshell::backend::test_handle(fresh.clone());
    assert!(second.use_session(Some(options)).await.is_err());
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 2);
    {
        let ids = h.state.request_ids.lock().unwrap();
        assert_ne!(
            ids[0], ids[1],
            "fresh handles need distinct creation authority"
        );
    }
    assert!(fresh.id().await.is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert_eq!(h.remote.id().await.unwrap(), ID);
    assert!(h.state.sandbox.lock().unwrap().is_some());
}
#[tokio::test]
async fn missing_restored_guest_never_creates_a_new_generation() {
    let h = harness(Mode::ExistingFailed).await;
    *h.state.sandbox.lock().unwrap() = None;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 0);
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn restored_guest_replacement_never_gains_cleanup_authority() {
    let h = harness(Mode::ExistingFailed).await;
    h.state
        .sandbox
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .metadata
        .as_mut()
        .unwrap()
        .id = FOREIGN.into();
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 0);
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert!(h.state.sandbox.lock().unwrap().is_some());
}
#[tokio::test]
async fn failed_new_admission_deletes_only_verified_generation_and_confirms_absence() {
    let h = harness(Mode::Failed).await;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert!(h.remote.id().await.is_err(), "execution was never admitted");
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 1);
    assert!(h.state.sandbox.lock().unwrap().is_none());
    assert_eq!(*h.state.delete_ids.lock().unwrap(), [Some(ID.into())]);
    h.remote.delete().await.unwrap();
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn failed_admission_cannot_change_its_authenticated_context() {
    let h = harness(Mode::Failed).await;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    let calls = h.state.calls.load(Ordering::SeqCst);
    let mut other = h.context.clone();
    other.actor_id = FOREIGN.into();
    assert!(h.remote.admit(other).await.is_err());
    assert_eq!(h.state.calls.load(Ordering::SeqCst), calls);
}
#[tokio::test]
async fn replacement_uuid_is_never_deleted_by_failed_admission_or_retry() {
    let h = harness(Mode::Replacement).await;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert!(h.remote.delete().await.is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert_eq!(
        h.state
            .sandbox
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .metadata
            .as_ref()
            .unwrap()
            .id,
        FOREIGN
    );
}
#[tokio::test]
async fn unknown_create_result_is_not_reported_clean_and_replays_original_intent_on_retry() {
    let h = harness(Mode::UnknownOnce).await;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert!(
        h.remote.delete().await.is_err(),
        "unknown creation cannot be silently called deleted"
    );
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    h.remote.admit(h.context.clone()).await.unwrap();
    assert_eq!(
        h.state.creates.load(Ordering::SeqCst),
        2,
        "retry must replay its original durable create, not adopt a lookup"
    );
    {
        let ids = h.state.request_ids.lock().unwrap();
        assert_eq!(ids[0], ids[1]);
    }
    h.remote.delete().await.unwrap();
    assert!(h.state.sandbox.lock().unwrap().is_none());
}
#[tokio::test]
async fn failed_compensation_retains_verified_private_authority_for_delete_retry() {
    let h = harness(Mode::DeleteFailureOnce).await;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 1);
    assert!(h.state.sandbox.lock().unwrap().is_some());
    h.remote.delete().await.unwrap();
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 2);
    assert!(h.state.sandbox.lock().unwrap().is_none());
}
#[tokio::test]
async fn existing_guest_is_not_auto_deleted_when_admission_fails() {
    let h = harness(Mode::ExistingFailed).await;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 0);
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert!(h.state.sandbox.lock().unwrap().is_some());
}
#[tokio::test]
async fn ready_wait_timeout_compensates_the_known_new_generation() {
    let h = harness(Mode::Pending).await;
    let remote = h.remote.clone();
    let context = h.context.clone();
    let task = tokio::spawn(async move { remote.admit(context).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while h.state.polls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(721)).await;
    tokio::time::resume();
    assert!(task.await.unwrap().is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 1);
    assert!(h.state.sandbox.lock().unwrap().is_none());
}

#[tokio::test]
async fn failed_seed_initialization_compensates_only_a_new_verified_guest() {
    let h = harness(Mode::SeedFailure).await;
    let handle = crate::openshell::backend::test_handle(h.remote.clone());
    let options = serde_json::json!({"networkPolicy":"deny-all", "identity":h.context});
    assert!(handle.use_session(Some(options)).await.is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 1);
    assert!(h.state.sandbox.lock().unwrap().is_none());
}
#[tokio::test]
async fn failed_seed_initialization_never_auto_deletes_an_adopted_guest() {
    let h = harness(Mode::ExistingSeedFailure).await;
    let handle = crate::openshell::backend::test_handle(h.remote.clone());
    let options = serde_json::json!({"networkPolicy":"deny-all", "identity":h.context});
    assert!(handle.use_session(Some(options)).await.is_err());
    assert_eq!(h.state.creates.load(Ordering::SeqCst), 0);
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert!(h.state.sandbox.lock().unwrap().is_some());
}

#[tokio::test]
async fn established_guest_is_not_auto_deleted_after_a_later_seed_failure() {
    let h = harness(Mode::SeedFailure).await;
    h.state.seed_failure.store(false, Ordering::SeqCst);
    let handle = crate::openshell::backend::test_handle(h.remote.clone());
    let options = serde_json::json!({"networkPolicy":"deny-all", "identity":h.context});
    assert!(handle.use_session(Some(options.clone())).await.is_ok());
    h.state.seed_failure.store(true, Ordering::SeqCst);
    assert!(handle.use_session(Some(options)).await.is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert!(h.state.sandbox.lock().unwrap().is_some());
}

#[tokio::test]
async fn a_retry_never_replaces_the_retained_cleanup_uuid_with_a_foreign_lookup() {
    let h = harness(Mode::Replacement).await;
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert!(h.remote.admit(h.context.clone()).await.is_err());
    assert!(h.remote.delete().await.is_err());
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 0);
    assert_eq!(
        h.state
            .sandbox
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .metadata
            .as_ref()
            .unwrap()
            .id,
        FOREIGN
    );
}
#[tokio::test]
async fn dropping_an_admission_future_preserves_verified_cleanup_authority() {
    let h = harness(Mode::Pending).await;
    let remote = h.remote.clone();
    let context = h.context.clone();
    let task = tokio::spawn(async move { remote.admit(context).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while h.state.polls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(h.remote.id().await.is_err());
    h.remote.delete().await.unwrap();
    assert_eq!(h.state.deletes.load(Ordering::SeqCst), 1);
    assert!(h.state.sandbox.lock().unwrap().is_none());
}
