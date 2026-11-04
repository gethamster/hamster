//! Protocol regression for the source/target transfer transaction.
use super::*;
use std::{
    collections::BTreeSet,
    pin::Pin,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context as PollContext, Poll},
};
use tonic::{Request, Response, Status};

#[derive(Default)]
struct Observed {
    requests: Mutex<BTreeSet<String>>,
    deleted: Mutex<BTreeSet<String>>,
    creates: AtomicUsize,
    imports: AtomicUsize,
    thaws: AtomicUsize,
    fail_create: AtomicBool,
    fail_import: AtomicBool,
    source_completed: AtomicBool,
    source_starts: AtomicUsize,
}
#[derive(Clone)]
struct Gateway(Arc<Observed>);
impl tonic::server::NamedService for Gateway {
    const NAME: &'static str = "openshell.v1.OpenShell";
}
impl tower::Service<http::Request<tonic::body::Body>> for Gateway {
    type Response = http::Response<tonic::body::Body>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, _: &mut PollContext<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        let state = self.0.clone();
        Box::pin(async move {
            let path = request.uri().path().to_owned();
            if path.ends_with("/CreateSandbox") {
                return Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                    .unary(Create(state), request)
                    .await);
            }
            if path.ends_with("/GetSandbox") {
                return Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                    .unary(Get(state.clone()), request)
                    .await);
            }
            if path.ends_with("/GetSandboxPolicyStatus") {
                return Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                    .unary(wire::LoadedPolicy, request)
                    .await);
            }
            if path.ends_with("/DeleteSandbox") {
                return Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                    .unary(Delete(state), request)
                    .await);
            }
            if path.ends_with("/StartSandbox") {
                return Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                    .unary(Start(state), request)
                    .await);
            }
            if path.ends_with("/StopSandbox") {
                return Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                    .unary(Stop, request)
                    .await);
            }
            Ok(tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                .streaming(Exec(state), request)
                .await)
        })
    }
}
fn sandbox(name: String, runtime: Runtime) -> wire::SandboxResponse {
    wire::SandboxResponse {
        sandbox: Some(wire::Sandbox {
            metadata: Some(wire::Meta {
                id: "00000000-0000-4000-8000-000000000099".into(),
                name,
                workspace: "test".into(),
                ..Default::default()
            }),
            spec: Some(wire::Spec {
                template: Some(wire::Template {
                    image: format!("registry.invalid/guest@sha256:{}", "a".repeat(64)),
                }),
                policy: Some(super::super::network::native_for_runtime(
                    &Profile::empty(),
                    runtime,
                )),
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
    }
}
struct Get(Arc<Observed>);
impl tonic::server::UnaryService<wire::Get> for Get {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Get>) -> Self::Future {
        let runtime = match request
            .metadata()
            .get("x-openshell-runtime")
            .and_then(|v| v.to_str().ok())
        {
            Some("standard") => Runtime::Standard,
            _ => Runtime::Docker,
        };
        let name = request.into_inner().name;
        if self.0.deleted.lock().unwrap().contains(&name) {
            return std::future::ready(Err(Status::not_found("deleted")));
        }
        let mut response = sandbox(name.clone(), runtime);
        if name == "source" && self.0.source_completed.load(Ordering::SeqCst) {
            response
                .sandbox
                .as_mut()
                .unwrap()
                .status
                .as_mut()
                .unwrap()
                .phase = 9;
        }
        std::future::ready(Ok(Response::new(response)))
    }
}
struct Start(Arc<Observed>);
impl tonic::server::UnaryService<wire::Lifecycle> for Start {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Lifecycle>) -> Self::Future {
        assert_eq!(request.get_ref().name, "source");
        self.0.source_completed.store(false, Ordering::SeqCst);
        self.0.source_starts.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(Response::new(sandbox(
            "source".into(),
            Runtime::Standard,
        ))))
    }
}
struct Delete(Arc<Observed>);
impl tonic::server::UnaryService<wire::Delete> for Delete {
    type Response = wire::Deleted;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Delete>) -> Self::Future {
        assert_eq!(
            request.metadata().get("x-openshell-runtime").unwrap(),
            "standard"
        );
        let request = request.into_inner();
        self.0.deleted.lock().unwrap().insert(request.name);
        std::future::ready(Ok(Response::new(wire::Deleted {
            outcome: 1,
            sandbox_id: "00000000-0000-4000-8000-000000000099".into(),
        })))
    }
}
struct Stop;
impl tonic::server::UnaryService<wire::Lifecycle> for Stop {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Lifecycle>) -> Self::Future {
        std::future::ready(Ok(Response::new(sandbox(
            request.into_inner().name,
            Runtime::Docker,
        ))))
    }
}
struct Create(Arc<Observed>);
impl tonic::server::UnaryService<wire::Create> for Create {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Create>) -> Self::Future {
        assert_eq!(
            request.metadata().get("x-openshell-runtime").unwrap(),
            "docker"
        );
        let request = request.into_inner();
        if self
            .0
            .requests
            .lock()
            .unwrap()
            .insert(request.request_id.clone())
        {
            self.0.creates.fetch_add(1, Ordering::SeqCst);
        }
        if self.0.fail_create.swap(false, Ordering::SeqCst) {
            return std::future::ready(Err(Status::unavailable("response lost after create")));
        }
        std::future::ready(Ok(Response::new(sandbox(request.name, Runtime::Docker))))
    }
}
struct Exec(Arc<Observed>);
impl tonic::server::StreamingService<wire::Input> for Exec {
    type Response = wire::Event;
    type ResponseStream = Pin<Box<dyn futures::Stream<Item = Result<wire::Event, Status>> + Send>>;
    type Future =
        Pin<Box<dyn Future<Output = Result<Response<Self::ResponseStream>, Status>> + Send>>;
    fn call(&mut self, request: Request<tonic::Streaming<wire::Input>>) -> Self::Future {
        let state = self.0.clone();
        Box::pin(async move {
            let mut input = request.into_inner();
            let Some(wire::input::Payload::Start(start)) =
                input.message().await?.and_then(|frame| frame.payload)
            else {
                return Err(Status::invalid_argument("start missing"));
            };
            let (sender, receiver) = tokio::sync::mpsc::channel(4);
            tokio::spawn(async move {
                while input.message().await.unwrap().is_some() {}
                let mut code = 0;
                let bytes = match start.command.get(1).map(String::as_str) {
                    Some("capability") => serde_json::to_vec(
                        &json!({"version":1,"capability":"docker","command_id":start.command[2]}),
                    )
                    .unwrap(),
                    Some("quiesce-export") => {
                        state.source_completed.store(true, Ordering::SeqCst);
                        b"deterministic-workspace-tar".to_vec()
                    }
                    Some("export") => b"deterministic-workspace-tar".to_vec(),
                    Some("import") => {
                        state.imports.fetch_add(1, Ordering::SeqCst);
                        if state.fail_import.swap(false, Ordering::SeqCst) {
                            code = 1;
                        }
                        vec![]
                    }
                    Some("thaw") => {
                        state.thaws.fetch_add(1, Ordering::SeqCst);
                        vec![]
                    }
                    Some("protocol") => b"openshell-kata-workspace/1\n".to_vec(),
                    _ => vec![],
                };
                let events = vec![
                    Ok(wire::Event {
                        payload: Some(wire::event::Payload::Stdout(wire::Bytes { data: bytes })),
                    }),
                    Ok(wire::Event {
                        payload: Some(wire::event::Payload::Exit(wire::Exit { exit_code: code })),
                    }),
                ];
                for event in events {
                    let _ = sender.send(event).await;
                }
            });
            Ok(Response::new(Box::pin(futures::stream::unfold(
                receiver,
                |mut receiver| async move { receiver.recv().await.map(|event| (event, receiver)) },
            )) as Self::ResponseStream))
        })
    }
}

async fn source(
    observed: Arc<Observed>,
) -> (
    Source,
    tempfile::TempDir,
    super::super::identity_fixture::IdentityFixture,
    tokio::task::JoinHandle<()>,
) {
    let identity = super::super::identity_fixture::IdentityFixture::start().await;
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|(stream, _)| stream), listener))
    });
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(Gateway(observed))
            .serve_with_incoming(incoming)
            .await
            .unwrap()
    });
    let mut config = Config::fixture();
    config.runtime = Runtime::Standard;
    config.state = root.path().to_owned();
    config.identity_file = identity.path.clone();
    config.endpoint = format!("http://{address}");
    config.docker = Some(super::super::config::Workload {
        template: config.workload_template.clone(),
        version: config.template_version.clone(),
        image: config.image.clone(),
    });
    let context = Context {
        actor_id: "00000000-0000-4000-8000-000000000001".into(),
        organization_id: "00000000-0000-4000-8000-000000000002".into(),
        conversation_id: "00000000-0000-4000-8000-000000000003".into(),
        project_id: "project".into(),
        external_grant_id: None,
    };
    let config = Arc::new(config);
    let mut rpc = Rpc::connect(config.clone(), context).await.unwrap();
    rpc.sandbox_id = Some("source-id".into());
    (
        Source {
            config,
            rpc,
            name: "source".into(),
            id: "00000000-0000-4000-8000-000000000099".into(),
            initial: Profile::empty(),
            requested: Arc::new(tokio::sync::RwLock::new(Some(Profile::empty()))),
            state: Arc::default(),
        },
        root,
        identity,
        server,
    )
}

#[tokio::test]
async fn concurrent_requests_commit_one_target_and_one_transfer() {
    let observed = Arc::new(Observed::default());
    let (source, _root, _identity, server) = source(observed.clone()).await;
    let command = uuid::Uuid::new_v4().to_string();
    let (a, b) = tokio::join!(source.request(&command), source.request(&command));
    assert!(a.unwrap() && b.unwrap());
    assert_eq!(observed.creates.load(Ordering::SeqCst), 1);
    assert_eq!(observed.imports.load(Ordering::SeqCst), 1);
    assert_eq!(
        source.state.active.get().unwrap().config.runtime,
        Runtime::Docker
    );
    server.abort();
}

#[tokio::test]
async fn unknown_create_and_failed_transfer_reuse_the_same_destination() {
    let observed = Arc::new(Observed::default());
    observed.fail_create.store(true, Ordering::SeqCst);
    let (source, _root, _identity, server) = source(observed.clone()).await;
    let command = uuid::Uuid::new_v4().to_string();
    assert!(source.request(&command).await.is_err());
    assert!(source.state.active.get().is_none());
    observed.fail_import.store(true, Ordering::SeqCst);
    assert!(source.request(&command).await.is_err());
    assert!(source.state.active.get().is_none());
    assert_eq!(observed.thaws.load(Ordering::SeqCst), 1);
    assert_eq!(observed.source_starts.load(Ordering::SeqCst), 1);
    assert!(!observed.source_completed.load(Ordering::SeqCst));
    assert!(source.request(&command).await.unwrap());
    assert_eq!(observed.creates.load(Ordering::SeqCst), 1);
    assert_eq!(observed.imports.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn committed_source_cleanup_verifies_absence_and_clears_its_record() {
    let observed = Arc::new(Observed::default());
    let (source, _root, _identity, server) = source(observed.clone()).await;
    assert!(
        source
            .request(&uuid::Uuid::new_v4().to_string())
            .await
            .unwrap()
    );
    let target = source.state.active.get().unwrap();
    assert!(
        cleanup_source(&source.config, &source.name, "wrong", &source.rpc.context)
            .await
            .is_err()
    );
    assert!(observed.deleted.lock().unwrap().is_empty());
    cleanup_source(
        &source.config,
        &source.name,
        target.id().await.unwrap(),
        &source.rpc.context,
    )
    .await
    .unwrap();
    assert!(read(&path(&source.config, &source.name)).unwrap().is_none());
    assert!(observed.deleted.lock().unwrap().contains(&source.name));
    server.abort();
}

#[tokio::test]
async fn interrupted_transfer_reuses_recorded_target_workload_after_catalog_update() {
    let observed = Arc::new(Observed::default());
    observed.fail_import.store(true, Ordering::SeqCst);
    let (mut source, _root, _identity, server) = source(observed.clone()).await;
    let original = source
        .config
        .for_runtime(Runtime::Docker)
        .unwrap()
        .workload();
    let command = uuid::Uuid::new_v4().to_string();
    assert!(source.request(&command).await.is_err());
    let mut updated = (*source.config).clone();
    let docker = updated.docker.as_mut().unwrap();
    docker.image = format!("registry.invalid/new@sha256:{}", "b".repeat(64));
    docker.version = "2".into();
    source.config = Arc::new(updated);
    assert!(source.request(&command).await.unwrap());
    assert_eq!(
        source.state.active.get().unwrap().config.workload(),
        original
    );
    assert_eq!(observed.creates.load(Ordering::SeqCst), 1);
    assert_eq!(observed.imports.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn restored_workload_requires_original_gateway_identity_and_never_recreates() {
    let observed = Arc::new(Observed::default());
    let (source, _root, _identity, server) = source(observed.clone()).await;
    let old = source.config.for_runtime(Runtime::Docker).unwrap();
    // Legacy metadata has no runtime. It still selects Docker and the recorded tuple.
    let metadata = serde_json::to_value(old.workload())
        .unwrap()
        .as_object()
        .unwrap()
        .clone();
    let mut current = (*source.config).clone();
    current.image = format!("registry.invalid/new@sha256:{}", "b".repeat(64));
    current.workload_template = "new-standard".into();
    current.template_version = "2".into();
    current.docker.as_mut().unwrap().version = "3".into();
    let restored = Arc::new(current.restore_workload(&metadata).unwrap());
    assert_eq!(restored.runtime, Runtime::Docker);
    assert_eq!(restored.workload(), old.workload());
    let remote = Remote::new(
        restored.clone(),
        source.name.clone(),
        Some(source.id.clone()),
    );
    admit_restored(&remote, &source.rpc.context).await.unwrap();
    assert_eq!(remote.id().await.unwrap(), source.id);
    let replaced = Remote::new(
        restored.clone(),
        source.name.clone(),
        Some(uuid::Uuid::new_v4().to_string()),
    );
    assert!(
        admit_restored(&replaced, &source.rpc.context)
            .await
            .is_err()
    );
    let mut wrong_provenance = (*restored).clone();
    wrong_provenance.template_version = "unexpected".into();
    let changed = Remote::new(
        Arc::new(wrong_provenance),
        source.name.clone(),
        Some(source.id.clone()),
    );
    assert!(admit_restored(&changed, &source.rpc.context).await.is_err());
    observed.deleted.lock().unwrap().insert(source.name.clone());
    let missing = Remote::new(restored, source.name.clone(), Some(source.id.clone()));
    assert!(admit_restored(&missing, &source.rpc.context).await.is_err());
    assert_eq!(observed.creates.load(Ordering::SeqCst), 0);
    server.abort();
}

async fn admit_restored(remote: &Remote, context: &Context) -> Result<()> {
    remote
        .admit_restored_network(context.clone(), Profile::empty(), Profile::empty())
        .await
}
