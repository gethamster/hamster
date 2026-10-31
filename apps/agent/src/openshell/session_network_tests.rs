//! Native gRPC lifecycle tests for loaded policy evidence and cancellation cleanup.
use super::*;
use crate::openshell::config::{Config, Context};
use adam::{InternalSandboxSession, SandboxSpawnOptions};
use std::{
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
};
use tonic::{Request, Response, Status};

const ID: &str = "00000000-0000-4000-8000-000000000099";

#[derive(Clone, Copy)]
enum Behavior {
    Loaded,
    Failed,
    Mismatched,
    HoldUpdate,
    HoldFailedStop,
    Stale,
}

struct Snapshot {
    id: String,
    baseline: Profile,
    requested: Profile,
    version: u32,
    active_version: u32,
    resource_version: u64,
    stops: Vec<Option<String>>,
}
struct State {
    behavior: Behavior,
    snapshot: Mutex<Snapshot>,
    update_entered: tokio::sync::Notify,
    stop_entered: tokio::sync::Notify,
    deletes: AtomicUsize,
}
impl State {
    fn sandbox(&self) -> wire::Sandbox {
        let state = self.snapshot.lock().expect("fixture state");
        wire::Sandbox {
            metadata: Some(wire::Meta {
                id: state.id.clone(),
                name: "system-test".into(),
                workspace: "test".into(),
                resource_version: state.resource_version,
                ..Default::default()
            }),
            spec: Some(wire::Spec {
                template: Some(wire::Template {
                    image: Config::fixture().image,
                }),
                policy: Some(network::native(&state.baseline)),
                ..Default::default()
            }),
            status: Some(wire::Status {
                phase: 2,
                current_policy_version: state.active_version,
            }),
            provenance: Some(wire::Provenance {
                name: "system-agent".into(),
                resource_version: "1".into(),
            }),
        }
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
        let method = request.uri().path().to_owned();
        Box::pin(async move {
            Ok(match method.as_str() {
                "/openshell.v1.OpenShell/GetSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Get(state), request)
                        .await
                }
                "/openshell.v1.OpenShell/GetSandboxPolicyStatus" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(PolicyStatus(state), request)
                        .await
                }
                "/openshell.v1.OpenShell/UpdateConfig" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Update(state), request)
                        .await
                }
                "/openshell.v1.OpenShell/StopSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Stop(state), request)
                        .await
                }
                "/openshell.v1.OpenShell/DeleteSandbox" => {
                    tonic::server::Grpc::new(tonic_prost::ProstCodec::default())
                        .unary(Delete(state), request)
                        .await
                }
                _ => panic!("unexpected fixture RPC: {method}"),
            })
        })
    }
}
struct Get(Arc<State>);
struct Delete(Arc<State>);
impl tonic::server::UnaryService<wire::Delete> for Delete {
    type Response = wire::Deleted;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, _: Request<wire::Delete>) -> Self::Future {
        self.0.deletes.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Err(Status::permission_denied(
            "existing VM must not be deleted",
        )))
    }
}
impl tonic::server::UnaryService<wire::Get> for Get {
    type Response = wire::SandboxResponse;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::Get>) -> Self::Future {
        assert_eq!(request.get_ref().name, "system-test");
        std::future::ready(Ok(Response::new(wire::SandboxResponse {
            sandbox: Some(self.0.sandbox()),
        })))
    }
}
struct PolicyStatus(Arc<State>);
impl tonic::server::UnaryService<wire::PolicyStatusRequest> for PolicyStatus {
    type Response = wire::PolicyStatus;
    type Future = std::future::Ready<Result<Response<Self::Response>, Status>>;
    fn call(&mut self, request: Request<wire::PolicyStatusRequest>) -> Self::Future {
        assert_eq!(
            request
                .metadata()
                .get("x-openshell-sandbox-id")
                .and_then(|value| value.to_str().ok()),
            Some(ID)
        );
        let state = self.0.snapshot.lock().expect("fixture state");
        let version = request.get_ref().version;
        let failed =
            version > 1 && matches!(self.0.behavior, Behavior::Failed | Behavior::HoldFailedStop);
        let mismatched = version > 1 && matches!(self.0.behavior, Behavior::Mismatched);
        let policy = if version == 1 || mismatched {
            &state.baseline
        } else {
            &state.requested
        };
        std::future::ready(Ok(Response::new(wire::PolicyStatus {
            active_version: state.active_version,
            revision: Some(wire::PolicyRevision {
                version: if version > 1 && matches!(self.0.behavior, Behavior::Stale) {
                    version - 1
                } else {
                    version
                },
                policy_hash: "a".repeat(64),
                status: if failed { 3 } else { 2 },
                policy: Some(network::native(policy)),
            }),
        })))
    }
}
struct Update(Arc<State>);
impl tonic::server::UnaryService<wire::UpdatePolicy> for Update {
    type Response = wire::UpdatedPolicy;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Self::Response>, Status>> + Send>>;
    fn call(&mut self, request: Request<wire::UpdatePolicy>) -> Self::Future {
        assert_eq!(
            request
                .metadata()
                .get("x-openshell-sandbox-id")
                .and_then(|value| value.to_str().ok()),
            Some(ID)
        );
        assert_eq!(
            request
                .metadata()
                .get("x-studio-operation-id")
                .and_then(|value| value.to_str().ok()),
            Some(request.get_ref().request_id.as_str())
        );
        let body = request.into_inner();
        let version = {
            let mut state = self.0.snapshot.lock().expect("fixture state");
            assert_eq!(body.expected_resource_version, state.resource_version);
            state.requested =
                network::parse_native(body.policy.as_ref().expect("requested policy"))
                    .expect("supported native request");
            state.version += 1;
            state.resource_version += 1;
            if !matches!(
                self.0.behavior,
                Behavior::Failed | Behavior::HoldFailedStop | Behavior::HoldUpdate
            ) {
                state.active_version = state.version;
            }
            state.version
        };
        self.0.update_entered.notify_one();
        let state = self.0.clone();
        Box::pin(async move {
            if matches!(state.behavior, Behavior::HoldUpdate) {
                std::future::pending::<()>().await;
            }
            Ok(Response::new(wire::UpdatedPolicy {
                version,
                policy_hash: "a".repeat(64),
            }))
        })
    }
}
struct Stop(Arc<State>);
impl tonic::server::UnaryService<wire::Lifecycle> for Stop {
    type Response = wire::SandboxResponse;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Self::Response>, Status>> + Send>>;
    fn call(&mut self, request: Request<wire::Lifecycle>) -> Self::Future {
        let stop = {
            let mut state = self.0.snapshot.lock().expect("fixture state");
            state.stops.push(
                request
                    .metadata()
                    .get("x-openshell-sandbox-id")
                    .map(|value| value.to_str().expect("UUID header").to_owned()),
            );
            state.stops.len()
        };
        self.0.stop_entered.notify_one();
        let state = self.0.clone();
        Box::pin(async move {
            if matches!(state.behavior, Behavior::HoldFailedStop) && stop == 1 {
                std::future::pending::<()>().await;
            }
            let mut sandbox = state.sandbox();
            sandbox.status.as_mut().expect("fixture status").phase = 7;
            Ok(Response::new(wire::SandboxResponse {
                sandbox: Some(sandbox),
            }))
        })
    }
}

struct Harness {
    remote: Arc<Remote>,
    state: Arc<State>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}
async fn harness(behavior: Behavior) -> Harness {
    let profile =
        Profile::parse(br#"{"version":1,"tcp_allow":[{"host":"example.com","port":443}]}"#)
            .expect("profile");
    let state = Arc::new(State {
        behavior,
        snapshot: Mutex::new(Snapshot {
            id: ID.into(),
            baseline: profile.clone(),
            requested: profile.clone(),
            version: 1,
            active_version: 1,
            resource_version: 1,
            stops: Vec::new(),
        }),
        update_entered: tokio::sync::Notify::new(),
        stop_entered: tokio::sync::Notify::new(),
        deletes: AtomicUsize::new(0),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fixture listener");
    let address = listener.local_addr().expect("fixture address");
    let incoming = futures::stream::unfold(listener, |listener| async move {
        Some((listener.accept().await.map(|(stream, _)| stream), listener))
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
            .expect("gRPC fixture");
    });
    let config = Config {
        identity_file,
        endpoint: format!("http://{address}"),
        network_profile: Some(profile.clone()),
        ..Config::fixture()
    };
    let remote = Arc::new(Remote::new(
        Arc::new(config),
        "system-test".into(),
        Some(ID.into()),
    ));
    remote
        .admit_network(
            Context {
                actor_id: "00000000-0000-4000-8000-000000000001".into(),
                organization_id: "00000000-0000-4000-8000-000000000002".into(),
                conversation_id: "00000000-0000-4000-8000-000000000003".into(),
                project_id: "project".into(),
                external_grant_id: None,
            },
            profile,
        )
        .await
        .expect("loaded initial capability");
    Harness {
        remote,
        state,
        server,
    }
}

#[tokio::test]
async fn loaded_narrowing_uses_active_revision_and_retains_original_baseline() {
    let fixture = harness(Behavior::Loaded).await;
    let initial = fixture
        .remote
        .current_network()
        .await
        .expect("initial capability");
    fixture
        .remote
        .replace_network(Profile::empty())
        .await
        .expect("loaded deny-all");
    assert_eq!(
        fixture
            .remote
            .current_network()
            .await
            .expect("current capability"),
        Profile::empty()
    );
    assert_eq!(
        fixture
            .remote
            .initial_network_intent()
            .expect("initial intent"),
        &initial
    );
    fixture
        .remote
        .replace_network(Profile::empty())
        .await
        .expect("a later policy update verifies active revision rather than immutable spec");
    assert_eq!(
        fixture.state.snapshot.lock().expect("state").version,
        2,
        "semantic no-op must not issue UpdateConfig"
    );
    assert!(
        fixture
            .state
            .snapshot
            .lock()
            .expect("fixture state")
            .stops
            .is_empty()
    );
}

#[tokio::test]
async fn a_network_noop_requires_fresh_identity_and_loaded_revision() {
    for behavior in [Behavior::Failed, Behavior::Stale, Behavior::Loaded] {
        let fixture = harness(behavior).await;
        let current = fixture
            .remote
            .current_network()
            .await
            .expect("initial policy");
        {
            let mut snapshot = fixture.state.snapshot.lock().expect("state");
            snapshot.version = 2;
            snapshot.active_version = 2;
            if matches!(behavior, Behavior::Loaded) {
                snapshot.id = "00000000-0000-4000-8000-000000000088".into();
            }
        }
        assert!(
            fixture.remote.replace_network(current).await.is_err(),
            "unverified no-op must be rejected"
        );
        assert_eq!(
            fixture.state.snapshot.lock().expect("state").version,
            2,
            "unverified no-op cannot dispatch UpdateConfig"
        );
    }
}

#[tokio::test]
async fn failed_or_mismatched_loaded_policies_disable_execution_and_stop_the_pinned_vm() {
    for behavior in [Behavior::Failed, Behavior::Mismatched] {
        let fixture = harness(behavior).await;
        assert!(
            fixture
                .remote
                .replace_network(Profile::empty())
                .await
                .is_err()
        );
        assert!(fixture.remote.current_network().await.is_err());
        assert!(
            fixture
                .remote
                .spawn(SandboxSpawnOptions {
                    cmd: "true".into(),
                    ..Default::default()
                })
                .await
                .is_err()
        );
        assert_eq!(
            fixture.state.snapshot.lock().expect("fixture state").stops,
            vec![Some(ID.into())]
        );
    }
}

#[tokio::test]
async fn cancelled_update_dispatches_owned_uuid_pinned_stop_and_does_not_restore_authority() {
    let fixture = harness(Behavior::HoldUpdate).await;
    let remote = fixture.remote.clone();
    let update = tokio::spawn(async move { remote.replace_network(Profile::empty()).await });
    tokio::time::timeout(
        Duration::from_secs(3),
        fixture.state.update_entered.notified(),
    )
    .await
    .expect("update dispatched");
    update.abort();
    assert!(update.await.expect_err("caller cancelled").is_cancelled());
    tokio::time::timeout(
        Duration::from_secs(3),
        fixture.state.stop_entered.notified(),
    )
    .await
    .expect("owned stop dispatched");
    assert!(fixture.remote.current_network().await.is_err());
    assert_eq!(
        fixture.state.snapshot.lock().expect("fixture state").stops,
        vec![Some(ID.into())]
    );
}

#[tokio::test]
async fn cancellation_during_failed_update_stop_keeps_the_cleanup_guard_armed() {
    let fixture = harness(Behavior::HoldFailedStop).await;
    let remote = fixture.remote.clone();
    let update = tokio::spawn(async move { remote.replace_network(Profile::empty()).await });
    tokio::time::timeout(
        Duration::from_secs(3),
        fixture.state.stop_entered.notified(),
    )
    .await
    .expect("failed-update stop dispatched");
    update.abort();
    assert!(update.await.expect_err("caller cancelled").is_cancelled());
    tokio::time::timeout(
        Duration::from_secs(3),
        fixture.state.stop_entered.notified(),
    )
    .await
    .expect("cancellation guard still dispatches owned stop");
    assert!(fixture.remote.current_network().await.is_err());
    assert_eq!(
        fixture.state.snapshot.lock().expect("fixture state").stops,
        vec![Some(ID.into()), Some(ID.into())]
    );
}

#[tokio::test]
async fn adoption_rejects_loaded_policy_broader_than_persisted_current_intent() {
    let fixture = harness(Behavior::Loaded).await;
    let remote = Remote::new(
        fixture.remote.config.clone(),
        "system-test".into(),
        Some(ID.into()),
    );
    let initial = fixture
        .remote
        .initial_network_intent()
        .expect("initial intent")
        .clone();
    let context = fixture
        .remote
        .identity()
        .expect("authenticated owner")
        .clone();
    assert!(
        remote
            .admit_restored_network(context, initial, Profile::empty())
            .await
            .is_err(),
        "matching immutable spec does not prove that persisted deny-all was loaded"
    );
    assert!(remote.current_network().await.is_err());
    assert_eq!(
        fixture.state.deletes.load(Ordering::SeqCst),
        0,
        "adoption failure cannot delete an existing sandbox"
    );
    assert!(
        fixture
            .state
            .snapshot
            .lock()
            .expect("fixture state")
            .stops
            .is_empty(),
        "a failed adoption does not gain cleanup ownership of an existing VM"
    );
}

#[tokio::test]
async fn initial_deny_all_cannot_be_widened_even_when_operator_profile_allows_the_host() {
    let fixture = harness(Behavior::Loaded).await;
    let operator = fixture
        .remote
        .config
        .network_profile
        .as_ref()
        .expect("operator ceiling")
        .clone();
    {
        let mut snapshot = fixture.state.snapshot.lock().expect("fixture state");
        snapshot.baseline = Profile::empty();
        snapshot.requested = Profile::empty();
    }
    let remote = Remote::new(
        fixture.remote.config.clone(),
        "system-test".into(),
        Some(ID.into()),
    );
    remote
        .admit_network(
            fixture
                .remote
                .identity()
                .expect("authenticated owner")
                .clone(),
            Profile::empty(),
        )
        .await
        .expect("explicit deny-all admitted");
    let allowed: adam::SandboxNetworkPolicy =
        serde_json::from_value(serde_json::json!({"allow":{"example.com":[{}]}}))
            .expect("SDK allow policy");
    assert!(
        remote.set_network_policy(allowed).await.is_err(),
        "the SDK cannot replace initial deny-all with operator-wide permission"
    );
    assert!(
        remote.replace_network(operator).await.is_err(),
        "internal mutation retains the same immutable ceiling"
    );
    assert_eq!(
        remote.current_network().await.expect("current deny-all"),
        Profile::empty()
    );
    assert_eq!(
        fixture
            .state
            .snapshot
            .lock()
            .expect("fixture state")
            .version,
        1,
        "no native update was dispatched"
    );
}
