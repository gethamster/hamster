//! Desired-state convergence eval: for each desired state, provider state and
//! owner record, what the owner does against a scripted placement and a mock
//! System lifecycle API. Real sandboxes are exercised on the local stack.
use super::*;
use anyhow::ensure;
use placement::{Inbound, Phase, Sandbox};
use std::{path::Path, sync::Mutex};
use system_identity::test_util::IdentityFixture;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method, path},
};

const LIFECYCLE: &str = "/internal/team/minions/lifecycle";
const THREAD: &str = "thread-1";
const NAME: &str = "tm-thread1";
const SANDBOX: &str = "sandbox-1";

/// Provider state as a map of name to (id, phase), plus a call log.
#[derive(Default)]
struct Scripted {
    sandboxes: Mutex<HashMap<String, (String, Phase)>>,
    calls: Mutex<Vec<String>>,
    /// Lookups fail as if access were unreachable or rate-limited.
    unreachable: Mutex<bool>,
    /// A provider start leaves the sandbox failed.
    start_fails: Mutex<bool>,
    /// A failing start also leaves access unreachable, as under a 429 burst.
    start_fails_unanswered: Mutex<bool>,
    provider_sync_fails: Mutex<bool>,
}

impl Scripted {
    fn log(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn set(&self, name: &str, id: &str, phase: Phase) -> Result<()> {
        let mut sandboxes = self.sandboxes.lock().unwrap();
        let entry = sandboxes.get_mut(name).context("sandbox not found")?;
        ensure!(entry.0 == id, "sandbox identity changed");
        entry.1 = phase;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Placement for Scripted {
    async fn sync_providers(
        &self,
        _: &Authority,
        name: &str,
        _: &str,
        desired: &[String],
        _: Option<&str>,
    ) -> Result<()> {
        self.log(format!("providers {name} {}", desired.join(",")));
        ensure!(
            !*self.provider_sync_fails.lock().unwrap(),
            "provider update unavailable"
        );
        Ok(())
    }

    async fn sandbox(&self, _: &Authority, name: &str) -> Result<Option<Sandbox>> {
        ensure!(!*self.unreachable.lock().unwrap(), "429 Too Many Requests");
        Ok(self
            .sandboxes
            .lock()
            .unwrap()
            .get(name)
            .map(|(id, phase)| Sandbox {
                id: id.clone(),
                phase: *phase,
            }))
    }
    async fn create(&self, _: &Authority, spec: &Create<'_>) -> Result<Sandbox> {
        self.log(format!("create {}", spec.name));
        let id = format!("{}-id", spec.name);
        self.sandboxes
            .lock()
            .unwrap()
            .insert(spec.name.to_owned(), (id.clone(), Phase::Ready));
        Ok(Sandbox {
            id,
            phase: Phase::Ready,
        })
    }
    async fn start(&self, _: &Authority, name: &str, id: &str) -> Result<()> {
        self.log(format!("start {name}"));
        if *self.start_fails.lock().unwrap() {
            self.set(name, id, Phase::Failed)?;
            if *self.start_fails_unanswered.lock().unwrap() {
                *self.unreachable.lock().unwrap() = true;
            }
            bail!("OpenShell sandbox failed readiness");
        }
        self.set(name, id, Phase::Ready)
    }
    async fn stop(&self, _: &Authority, name: &str, id: &str) -> Result<Sandbox> {
        self.log(format!("stop {name}"));
        self.set(name, id, Phase::Stopped)?;
        Ok(Sandbox {
            id: id.to_owned(),
            phase: Phase::Stopped,
        })
    }
    async fn delete(&self, _: &Authority, name: &str, _: &str) -> Result<()> {
        self.log(format!("delete {name}"));
        self.sandboxes.lock().unwrap().remove(name);
        Ok(())
    }
    async fn exec(
        &self,
        _: &Authority,
        _: &str,
        _: &str,
        _: Vec<String>,
        _: Vec<u8>,
    ) -> Result<()> {
        Ok(())
    }
    async fn forward(
        &self,
        _: &Authority,
        _: &str,
        _: &str,
        _: u16,
        _: adam::BoxStream<'static, bytes::Bytes>,
    ) -> Result<Inbound> {
        bail!("the eval opens no sandbox connections")
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Harness {
    owner: Owner,
    placement: Arc<Scripted>,
    system: MockServer,
    _identity: IdentityFixture,
    _root: tempfile::TempDir,
}

/// The owner's own record of the thread.
#[derive(Clone, Copy)]
enum Held {
    Record,
    /// Written before placement authority existed.
    WithoutAuthority,
    Nothing,
}

impl Harness {
    /// An owner for one thread at generation 3 whose sandbox is in `phase` (None:
    /// the provider no longer has it).
    async fn thread(phase: Option<Phase>, mocks: Vec<Mock>) -> Self {
        Self::holding(Held::Record, phase, mocks).await
    }

    async fn holding(held: Held, phase: Option<Phase>, mocks: Vec<Mock>) -> Self {
        let identity = IdentityFixture::start().await;
        let root = tempfile::tempdir().unwrap();
        let mut record = json!({"name":NAME,"port":free_port(),"relayPort":free_port(),
            "sandboxId":SANDBOX,"generation":3,"memberId":"member-1",
            "authority":{"actor":"member-1","organization":"org-1","conversation":"conversation-1"}});
        let state = match held {
            Held::Record => json!({ THREAD: record }),
            Held::WithoutAuthority => {
                record.as_object_mut().unwrap().remove("authority");
                json!({ THREAD: record })
            }
            Held::Nothing => json!({}),
        };
        std::fs::write(root.path().join("owner-state.json"), state.to_string()).unwrap();
        let placement = Arc::new(Scripted::default());
        if let Some(phase) = phase {
            placement
                .sandboxes
                .lock()
                .unwrap()
                .insert(NAME.into(), (SANDBOX.into(), phase));
        }
        let system = MockServer::start().await;
        for mock in mocks {
            system.register(mock).await;
        }
        let owner = Owner::with_placement(
            config(root.path(), &system.uri(), &identity.path),
            placement.clone(),
            route::Routes::default(),
        )
        .unwrap();
        Self {
            owner,
            placement,
            system,
            _identity: identity,
            _root: root,
        }
    }

    /// Lifecycle bodies the owner sent with this action.
    async fn sent(&self, action: &str) -> Vec<Value> {
        self.system
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
            .filter(|body| body["action"] == action)
            .collect()
    }
}

fn config(root: &Path, system: &str, identity: &Path) -> Config {
    let policy = system_sandbox_placement_policy::SandboxPolicy::parse("version: 1\n").unwrap();
    Config {
        root: root.to_owned(),
        sandbox_access: "http://127.0.0.1:1".into(),
        sandbox_workspace: "eval".into(),
        sandbox_access_ca: None,
        policy: policy.clone(),
        workspace_policy: policy,
        model_provider: None,
        system_url: system.to_owned(),
        ingress_listen: "127.0.0.1:0".parse().unwrap(),
        ingress_url: "http://127.0.0.1:1".into(),
        vault_dir: root.join("oauth-vault"),
        first_port: free_port(),
        interval_ms: 100,
        identity_file: identity.to_owned(),
        identity: system_identity::ServiceClient::load(identity).unwrap(),
    }
}

fn lifecycle(action: &str, status: u16) -> Mock {
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({ "action": action })))
        .respond_with(ResponseTemplate::new(status).set_body_json(json!({})))
}

/// System's desired state for the thread at generation 3.
fn desired(want: &str, phase: &str) -> Value {
    json!({"kind":"thread","threadId":THREAD,"want":want,"phase":phase,"generation":3,
        "sandboxId":SANDBOX,"sandboxName":NAME,"workspaceId":"workspace-1",
        "conversationId":"conversation-1","organizationId":"org-1","actorId":"member-1",
        "claudeSubscription":false})
}

/// Starts the not-serving window as if it opened before the startup window.
fn expire_window(h: &mut Harness) {
    h.owner.starting_since.insert(
        THREAD.into(),
        Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
    );
}

// Serving environments: observed against the provider, losses reported.

#[tokio::test]
async fn serving_but_missing_is_reported_lost() {
    let mut h = Harness::thread(None, vec![lifecycle("lost", 200)]).await;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    let lost = h.sent("lost").await;
    assert_eq!(lost[0]["generation"], 3);
    assert_eq!(
        lost[0]["reason"],
        "provider confirmed the sandbox is missing"
    );
}

#[tokio::test]
async fn serving_but_stopped_outside_system_is_reported_lost() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("lost", 200)]).await;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(
        h.sent("lost").await[0]["reason"],
        "sandbox stopped outside System"
    );
    assert!(
        h.placement.calls().is_empty(),
        "reporting changes no sandbox"
    );
}

#[tokio::test]
async fn a_deleting_sandbox_is_missing() {
    let mut h = Harness::thread(Some(Phase::Deleting), vec![lifecycle("lost", 200)]).await;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(
        h.sent("lost").await[0]["reason"],
        "provider is deleting the sandbox"
    );
}

#[tokio::test]
async fn not_serving_is_reported_only_after_the_window() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![lifecycle("lost", 200)]).await;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert!(
        h.sent("lost").await.is_empty(),
        "the window has just opened"
    );
    expire_window(&mut h);
    h.owner.next_check.clear();
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(
        h.sent("lost").await[0]["reason"],
        "sandbox stayed Failed beyond the startup window"
    );
}

#[tokio::test]
async fn an_unreachable_provider_keeps_the_window_running() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![lifecycle("lost", 200)]).await;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    let opened = h.owner.starting_since[THREAD];
    *h.placement.unreachable.lock().unwrap() = true;
    h.owner.next_check.clear();
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(
        h.owner.starting_since.get(THREAD),
        Some(&opened),
        "429 is not news"
    );
    assert!(h.sent("lost").await.is_empty());
}

#[tokio::test]
async fn a_serving_environment_without_a_record_is_reported_lost() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("lost", 200)]).await;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(
        h.sent("lost").await[0]["reason"],
        "the owner holds no record of this environment"
    );
}

#[tokio::test]
async fn a_planned_stop_is_left_alone() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    for _ in 0..2 {
        h.owner
            .converge(&desired("stop", "suspended"))
            .await
            .unwrap();
    }
    assert!(h.sent("lost").await.is_empty(), "System wants it stopped");
    assert!(h.placement.calls().is_empty());
}

// Next generation: first boot, wake or recovery, reusing the sandbox when it exists.

/// What the owner did to bring up the next generation from `phase`.
async fn next_generation(phase: &str, observed: Option<Phase>, held: Held) -> (Vec<String>, Value) {
    // Activation is where the eval stops: booting needs a real agent.
    let mut h = Harness::holding(held, observed, vec![lifecycle("activate", 409)]).await;
    let _ = h.owner.converge(&desired("run", phase)).await;
    let activate = h
        .sent("activate")
        .await
        .first()
        .cloned()
        .unwrap_or_default();
    (h.placement.calls(), activate)
}

#[tokio::test]
async fn the_next_generation_reuses_a_sandbox_that_exists() {
    for (phase, observed) in [
        ("lost", Phase::Stopped),
        ("lost", Phase::Ready),
        ("suspended", Phase::Stopped),
    ] {
        let (calls, activate) = next_generation(phase, Some(observed), Held::Record).await;
        assert_eq!(calls, [format!("start {NAME}")], "{phase}/{observed:?}");
        assert_eq!(activate["generation"], 4);
        assert_eq!(activate["sandboxId"], SANDBOX, "same sandbox and files");
    }
}

#[tokio::test]
async fn the_next_generation_creates_a_sandbox_when_it_is_gone() {
    for phase in ["lost", "suspended"] {
        let (calls, activate) = next_generation(phase, None, Held::Record).await;
        assert_eq!(calls, ["create tm-thread1-4"], "{phase}");
        assert_eq!(activate["sandboxId"], "tm-thread1-4-id");
    }
}

#[tokio::test]
async fn a_stuck_sandbox_is_restarted_by_the_provider_first() {
    let (calls, activate) = next_generation("lost", Some(Phase::Failed), Held::Record).await;
    assert_eq!(calls, [format!("stop {NAME}"), format!("start {NAME}")]);
    assert_eq!(activate["sandboxId"], SANDBOX);
}

#[tokio::test]
async fn a_stuck_sandbox_that_will_not_restart_is_replaced() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![lifecycle("activate", 409)]).await;
    *h.placement.start_fails.lock().unwrap() = true;
    let _ = h.owner.converge(&desired("run", "lost")).await;
    assert_eq!(
        h.placement.calls(),
        [
            format!("stop {NAME}"),
            format!("start {NAME}"),
            format!("delete {NAME}"),
            "create tm-thread1-4".into()
        ]
    );
}

#[tokio::test]
async fn an_unanswered_restart_never_deletes_the_sandbox() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![lifecycle("activate", 409)]).await;
    *h.placement.start_fails.lock().unwrap() = true;
    *h.placement.start_fails_unanswered.lock().unwrap() = true;
    assert!(
        h.owner.converge(&desired("run", "lost")).await.is_err(),
        "retried later"
    );
    assert_eq!(
        h.placement.calls(),
        [format!("stop {NAME}"), format!("start {NAME}")],
        "a 429 says nothing about the sandbox, so its files are kept"
    );
}

#[tokio::test]
async fn a_record_without_authority_adopts_systems() {
    let (calls, activate) =
        next_generation("lost", Some(Phase::Stopped), Held::WithoutAuthority).await;
    assert_eq!(calls, [format!("start {NAME}")]);
    assert_eq!(activate["sandboxId"], SANDBOX);
}

#[tokio::test]
async fn a_lost_thread_without_a_record_is_rebuilt_under_a_new_name() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let _ = h.owner.converge(&desired("run", "lost")).await;
    assert_eq!(
        h.placement.calls(),
        ["create tm-thread1-4"],
        "never the first name a leftover may hold"
    );
    assert_eq!(h.owner.store.records[THREAD].name, "tm-thread1-4");
}

// Planned stops.

#[tokio::test]
async fn a_quiesced_thread_is_stopped_after_acknowledging() {
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![lifecycle("acknowledge", 200), lifecycle("stopped", 200)],
    )
    .await;
    h.owner
        .converge(&desired("stop", "quiesced"))
        .await
        .unwrap();
    assert_eq!(h.sent("acknowledge").await.len(), 1);
    assert_eq!(h.placement.calls(), [format!("stop {NAME}")]);
    assert_eq!(h.sent("stopped").await.len(), 1);
}

#[tokio::test]
async fn a_stop_resumes_after_an_owner_restart() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("stopped", 200)]).await;
    h.owner
        .converge(&desired("stop", "suspending"))
        .await
        .unwrap();
    assert!(
        h.sent("acknowledge").await.is_empty(),
        "already acknowledged"
    );
    assert_eq!(h.sent("stopped").await.len(), 1);
}

#[tokio::test]
async fn provider_revisions_converge_only_after_serving_and_retry_until_acknowledged() {
    for workspace in [false, true] {
        let action = if workspace {
            "workspace_providers_refreshed"
        } else {
            "providers_refreshed"
        };
        let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle(action, 200)]).await;
        let health = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/healthz"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&health)
            .await;
        let key = if workspace {
            workspace_key("project-1")
        } else {
            THREAD.into()
        };
        let record = h.owner.store.get(THREAD).unwrap().clone();
        let record = Record {
            port: health.address().port(),
            kind: workspace.then(|| "workspace".into()),
            ..record
        };
        h.owner.store.put(&key, record).unwrap();
        // The eval supplies a healthy local agent directly, so no VM tunnel opens.
        h.owner.tunnels.insert(
            key.clone(),
            [tokio::spawn(async {}), tokio::spawn(async {})],
        );
        h.owner
            .next_check
            .insert(key.clone(), Instant::now() + CHECK_INTERVAL);
        let mut env = desired("run", "active");
        env["kind"] = json!(if workspace { "workspace" } else { "thread" });
        env["projectId"] = json!("project-1");
        env["providerRevision"] = json!(4);
        env["appliedProviderRevision"] = json!(3);
        env["modelProviders"] = json!(["system-provider-new"]);

        h.owner.converge(&env).await.unwrap();
        assert!(
            h.placement.calls().is_empty(),
            "checks retain their cadence"
        );
        h.owner.next_check.clear();
        *h.placement.provider_sync_fails.lock().unwrap() = true;
        assert!(h.owner.converge(&env).await.is_err());
        assert!(h.sent(action).await.is_empty(), "failed sync must not ack");
        h.owner.next_check.clear();
        *h.placement.provider_sync_fails.lock().unwrap() = false;
        h.owner.converge(&env).await.unwrap();
        let receipts = h.sent(action).await;
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["generation"], 3);
        assert_eq!(receipts[0]["providerRevision"], 4);
        assert_eq!(
            receipts[0][if workspace { "projectId" } else { "threadId" }],
            json!(if workspace { "project-1" } else { THREAD })
        );
        assert_eq!(
            h.placement.calls(),
            [
                format!("providers {NAME} system-provider-new"),
                format!("providers {NAME} system-provider-new")
            ]
        );
        env["appliedProviderRevision"] = json!(4);
        h.owner.converge(&env).await.unwrap();
        assert_eq!(
            h.placement.calls().len(),
            2,
            "acknowledged revision is idle"
        );
        assert_eq!(h.sent(action).await.len(), 1);
    }
}

#[tokio::test]
async fn provider_revisions_do_not_mutate_a_nonserving_sandbox() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
    let mut env = desired("run", "active");
    env["providerRevision"] = json!(4);
    env["appliedProviderRevision"] = json!(3);
    h.owner.converge(&env).await.unwrap();
    assert!(h.placement.calls().is_empty());
    assert!(h.sent("providers_refreshed").await.is_empty());
}
