//! Desired-state convergence eval: for each desired state, provider state and
//! owner record, what the owner does against a scripted placement and a mock
//! System lifecycle API. Real sandboxes are exercised on the local stack.
use super::*;
use anyhow::ensure;
use placement::{Admitted, Inbound, Phase, Sandbox};
use prost::Message;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};
use system_identity::test_util::IdentityFixture;
use test_ports::free_port;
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
    sandbox_authorities: Mutex<Vec<(String, Authority)>>,
    /// The calls access admits in a minute, when the minute began and how many it
    /// admitted (`Scripted::admit`). None: no limit.
    access_window: Mutex<Option<(usize, tokio::time::Instant, usize)>>,
    /// Lookups of old sandboxes access answered.
    access_answered: Mutex<usize>,
    /// The sandbox, by name, whose providers cannot be released.
    release_fails: Mutex<Option<String>>,
    /// Lookups fail as if access were unreachable or rate-limited.
    unreachable: Mutex<bool>,
    /// The provider has no node for the sandbox yet, as during a node scale-up.
    unschedulable: Mutex<bool>,
    /// The provider put the start of a starting sandbox to sleep, until it takes another.
    asleep: Mutex<bool>,
    /// Sandboxes, by name, whose start waits for a node no cluster has yet.
    unschedulable_starts: Mutex<std::collections::HashSet<String>>,
    /// Sandboxes, by name, whose start the gateway answers with this status, and the phase
    /// they are in after it.
    start_errors: Mutex<HashMap<String, (Phase, tonic::Status)>>,
    /// A provider start leaves the sandbox failed.
    start_fails: Mutex<bool>,
    /// A failing start also leaves access unreachable, as under a 429 burst.
    start_fails_unanswered: Mutex<bool>,
    provider_sync_fails: Mutex<bool>,
    provider_sync_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// A create leaves its sandbox failed, as when the workload never serves.
    create_fails: Mutex<bool>,
    create_refused: Mutex<bool>,
    /// Sandboxes, by name, whose creation Studio refuses, as it does for a finished thread.
    create_denied: Mutex<std::collections::HashSet<String>>,
    /// The gateway refuses a replay of a request it admitted whose answer was lost.
    create_uncertain: Mutex<bool>,
    lookup_denied: Mutex<bool>,
    /// A successful admission response is lost after allocation.
    ambiguous_create: Mutex<bool>,
    ambiguous_create_allocates: Mutex<bool>,
    replay_creates: Mutex<bool>,
    create_ledger: Mutex<HashMap<String, (Value, String)>>,
    admitted_phase: Mutex<Option<Phase>>,
    admitted_payloads: Mutex<Vec<Value>>,
    fail_save_after_admission: Mutex<Option<PathBuf>>,
    preflight_fails: Mutex<bool>,
    /// The sandbox's own helper refuses the export, as an older image's does.
    preflight_refused: Mutex<bool>,
    /// The provider refuses every start and the sandbox stays stopped, as a
    /// Docker-capable sandbox past its 24-hour limit does.
    start_refused: Mutex<bool>,
    start_commit_lost: Mutex<bool>,
    preflight_requests: Mutex<Vec<(Authority, String, String)>>,
    /// The Docker command the sandbox recorded with its request, if any.
    docker_trigger: Mutex<Option<String>>,
    /// Each docker gate written, as `<name> <gate>`.
    docker_gates: Mutex<Vec<String>>,
    /// Each provider reference publish, as `<name>`, after the calls logged before it.
    published_references: Mutex<Vec<(String, usize)>>,
    /// Logical stage markers only; these do not model native guest files or process death.
    staged_targets: Mutex<std::collections::HashSet<String>>,
    create_requests: Mutex<Vec<Option<String>>>,
    /// (sandbox name, workload template) of each create.
    created_templates: Mutex<Vec<(String, String)>>,
    expected_create_state: Mutex<Option<PathBuf>>,
    /// Deletion is refused, as when a driver operation is still pending.
    delete_fails: Mutex<bool>,
    delete_pending: Mutex<bool>,
    delete_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    delete_transport_fails: Mutex<bool>,
    delete_rejected: Mutex<bool>,
    delete_requests: Mutex<Vec<String>>,
    expected_delete_state: Mutex<Option<PathBuf>>,
    upload_denied: Mutex<bool>,
    /// The answers the next uploads get instead of being stored, last one first.
    uploads_declined: Mutex<Vec<tonic::Status>>,
    /// Files written into sandboxes: (guest path, bytes).
    uploads: Mutex<Vec<(String, Vec<u8>)>>,
    docker_requests: Mutex<Vec<String>>,
    /// The `oom_kill` count the sandbox's memory cgroup reports; None: unreadable.
    oom_kills: Mutex<Option<u64>>,
    /// Commands in the sandbox are refused, as when a gateway restart invalidated
    /// its supervisor's token.
    exec_unauthenticated: Mutex<bool>,
    /// The gateway declines sandbox commands at its admission limit.
    exec_refused: Mutex<bool>,
    transfer_fails: Mutex<bool>,
    /// Access answers the copy with this status.
    transfer_refused: Mutex<Option<tonic::Status>>,
    /// Access answers the thaw of the source with this status.
    thaw_refused: Mutex<Option<tonic::Status>>,
    transfer_gates: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    restore_definitions_fails: Mutex<bool>,
    docker_cli_missing: Mutex<bool>,
    /// The sandbox's agent predates `provider-environment --hosted-coding` and refuses it.
    hosted_coding_refused: Mutex<bool>,
    /// Access's start image report on each create.
    start_image: Mutex<Option<Value>>,
    /// The `binding.json` the entry moved into `current/` and the agent serves.
    serving: Mutex<Option<Value>>,
    /// What the entry recorded in `current/stopped` when the agent stopped.
    stopped: Mutex<Option<String>>,
    /// The bootstrap's answer to `agent_bundle::AWAITING_SCRIPT`.
    awaiting: Mutex<Option<&'static str>>,
    forward_health: bool,
    stop_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    stop_gates: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// Holds up the deletion of a sandbox, by name.
    delete_gates: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// A sandbox port answers health checks and never closes a connection by itself, as the
    /// agent does. Access lets no deletion through while one is open (its `fences.rs`).
    forward_keeps_alive: Mutex<bool>,
    streams: Arc<std::sync::atomic::AtomicUsize>,
    stop_refused: Mutex<bool>,
    stop_observation: Mutex<Option<(String, Phase)>>,
    stop_denied_names: Mutex<std::collections::HashSet<String>>,
    stop_unavailable_once: Mutex<std::collections::HashSet<String>>,
    start_gates: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// The gateway refuses to start a sandbox in Error until it is stopped, as
    /// after its container exited outside a failed main process.
    error_needs_stop: Mutex<bool>,
    /// State visible after the first refused Start, or after a refused Stop.
    start_transition: Mutex<Option<(String, Phase)>>,
    stop_transition: Mutex<Option<(String, Phase, tonic::Code)>>,
    /// The cause the provider names for every sandbox it reports.
    trouble: Mutex<Option<placement::Trouble>>,
}

impl Scripted {
    fn limit_access(&self, limit: usize) {
        *self.access_window.lock().unwrap() = Some((limit, tokio::time::Instant::now(), 0));
    }
    /// Admits one call as sandbox access does (its `limits.rs`): a fixed minute.
    fn admit(&self) -> Result<()> {
        if let Some((limit, opened, admitted)) = self.access_window.lock().unwrap().as_mut() {
            if opened.elapsed() >= Duration::from_secs(60) {
                (*opened, *admitted) = (tokio::time::Instant::now(), 0);
            }
            if *admitted >= *limit {
                return Err(crate::openshell::rpc::status_error(
                    "OpenShell lookup returned",
                    &tonic::Status::internal("HTTP 429 Too Many Requests: rate_limited"),
                ));
            }
            *admitted += 1;
        }
        Ok(())
    }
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
    async fn docker_requests(&self, _: &Authority, _: &str, _: &str) -> Result<Vec<String>> {
        if *self.exec_refused.lock().unwrap() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell execution returned",
                &tonic::Status::resource_exhausted("admission limit reached"),
            ));
        }
        if *self.exec_unauthenticated.lock().unwrap() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell execution returned",
                &tonic::Status::unauthenticated("supervisor token rejected"),
            ));
        }
        Ok(self.docker_requests.lock().unwrap().clone())
    }
    async fn docker_trigger(&self, _: &Authority, _: &str, _: &str, _: &str) -> Option<String> {
        self.docker_trigger.lock().unwrap().clone()
    }
    /// The copy check shares the preflight's switches and request log.
    async fn measure_workspace(&self, source: &Authority, name: &str, id: &str) -> Result<()> {
        self.preflight_workspace(source, name, id).await
    }
    async fn preflight_workspace(&self, source: &Authority, name: &str, id: &str) -> Result<()> {
        self.preflight_requests
            .lock()
            .unwrap()
            .push((source.clone(), name.into(), id.into()));
        let catalog = self.sandboxes.lock().unwrap();
        ensure!(
            catalog
                .get(name)
                .is_some_and(|(current, phase)| current == id && *phase != Phase::Deleting),
            "preflight source unavailable"
        );
        ensure!(
            !*self.preflight_fails.lock().unwrap(),
            "logical export exceeds transfer limit"
        );
        if *self.preflight_refused.lock().unwrap() {
            return Err(placement::HelperRefused {
                exit_code: 1,
                stderr: "kata-workspace: a path led outside of the filesystem\n".into(),
            }
            .into());
        }
        Ok(())
    }
    async fn transfer_workspace(
        &self,
        source: &Authority,
        source_name: &str,
        source_id: &str,
        target: &Authority,
        target_name: &str,
        target_id: &str,
    ) -> Result<()> {
        ensure!(
            source.runtime == target.runtime
                || (source.runtime == crate::openshell::runtime::Runtime::Standard
                    && target.runtime == crate::openshell::runtime::Runtime::Docker)
        );
        if let Some(path) = self.expected_create_state.lock().unwrap().as_ref() {
            let records: BTreeMap<String, Record> = serde_json::from_slice(&std::fs::read(path)?)?;
            ensure!(
                records.values().any(|record| record
                    .promotion
                    .as_ref()
                    .is_some_and(|intent| intent.target_name == target_name
                        && intent.target_id.as_deref() == Some(target_id))),
                "admitted target identity was not persisted before transfer"
            );
        }
        self.log(format!("transfer {source_name} {target_name}"));
        let gate = self
            .transfer_gates
            .lock()
            .unwrap()
            .get(source_name)
            .cloned();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        self.staged_targets
            .lock()
            .unwrap()
            .insert(target_name.to_owned());
        self.set(source_name, source_id, Phase::Other)?;
        if let Some(status) = self.transfer_refused.lock().unwrap().as_ref() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                status,
            ));
        }
        ensure!(!*self.transfer_fails.lock().unwrap(), "transfer failed");
        Ok(())
    }
    async fn capture(
        &self,
        _: &Authority,
        _: &str,
        _: &str,
        command: Vec<String>,
    ) -> Result<Vec<u8>> {
        if command.get(1).map(String::as_str) == Some("/sys/fs/cgroup/memory.events") {
            let kills = (*self.oom_kills.lock().unwrap()).context("no memory cgroup")?;
            return Ok(format!("low 0\nhigh 0\nmax 3\noom 1\noom_kill {kills}\n").into_bytes());
        }
        if command.get(1).map(String::as_str) == Some(SERVED_BINDING) {
            let serving = self.serving.lock().unwrap().clone();
            return Ok(serde_json::to_vec(&serving.context("no current boot")?)?);
        }
        if command.get(2).map(String::as_str) == Some(agent_bundle::AWAITING_SCRIPT) {
            let answer = (*self.awaiting.lock().unwrap()).context("no bootstrap answer")?;
            return Ok(format!("{answer}\n").into_bytes());
        }
        if command.get(2).map(String::as_str) == Some(boot::STOPPED_SCRIPT) {
            let stopped = self.stopped.lock().unwrap().clone();
            return Ok(stopped.unwrap_or_default().into_bytes());
        }
        if command
            .get(2)
            .is_some_and(|script| script.contains("system-sandbox/contract"))
        {
            // An image that still carries its own agent: nothing to deliver.
            return Ok(b"\n\n".to_vec());
        }
        Ok(b"openshell-kata-workspace/1\n".to_vec())
    }
    async fn sync_providers(
        &self,
        _: &Authority,
        name: &str,
        _: &str,
        desired: &[String],
        _: Option<&str>,
    ) -> Result<()> {
        self.log(format!("providers {name} {}", desired.join(",")));
        let gate = self.provider_sync_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        ensure!(
            !*self.provider_sync_fails.lock().unwrap(),
            "provider update unavailable"
        );
        Ok(())
    }

    async fn release_absent_providers(
        &self,
        _: &Authority,
        name: &str,
        _: &str,
        keep: &[String],
        _: Option<&str>,
    ) -> Result<()> {
        self.admit()?;
        self.log(format!("release {name} [{}]", keep.join(",")));
        ensure!(
            self.release_fails.lock().unwrap().as_deref() != Some(name),
            "provider detach failed"
        );
        Ok(())
    }

    async fn sandbox(&self, authority: &Authority, name: &str) -> Result<Option<Sandbox>> {
        self.sandbox_authorities
            .lock()
            .unwrap()
            .push((name.to_owned(), authority.clone()));
        self.admit()?;
        if name.starts_with("tm-old-") {
            *self.access_answered.lock().unwrap() += 1;
        }
        if *self.lookup_denied.lock().unwrap() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::permission_denied("placement denied"),
            ));
        }
        ensure!(!*self.unreachable.lock().unwrap(), "429 Too Many Requests");
        Ok(self
            .sandboxes
            .lock()
            .unwrap()
            .get(name)
            .map(|(id, phase)| Sandbox {
                id: id.clone(),
                phase: *phase,
                unschedulable: *self.unschedulable.lock().unwrap(),
                asleep: *phase == Phase::Starting && *self.asleep.lock().unwrap(),
                coming_up: false,
                trouble: *self.trouble.lock().unwrap(),
            }))
    }
    async fn admit_create(&self, authority: &Authority, spec: &Create<'_>) -> Result<Admitted> {
        self.log(format!("create {}", spec.name));
        self.created_templates
            .lock()
            .unwrap()
            .push((spec.name.to_owned(), spec.template.to_owned()));
        let payload = json!({
            "authority": authority, "name": spec.name, "template": spec.template,
            "policy": spec.policy.encode_to_vec(), "providers": spec.providers,
            "command": spec.command,
        });
        self.admitted_payloads.lock().unwrap().push(payload.clone());
        if let Some(path) = self.expected_create_state.lock().unwrap().as_ref() {
            let records: BTreeMap<String, Record> = serde_json::from_slice(&std::fs::read(path)?)?;
            let initial = records.values().any(|record| {
                record.name == spec.name && record.creation_request_id.as_deref() == spec.request_id
            });
            let promotion = records
                .values()
                .filter_map(|record| record.promotion.as_ref())
                .filter_map(|intent| intent.create.as_ref())
                .any(|saved| {
                    Some(saved.request_id.as_str()) == spec.request_id
                        && saved.target_name == spec.name
                        && saved.authority == *authority
                        && saved.template == spec.template
                        && saved.policy == spec.policy.encode_to_vec()
                        && saved.providers == spec.providers
                        && saved
                            .command
                            .iter()
                            .map(String::as_str)
                            .eq(spec.command.iter().copied())
                });
            ensure!(
                initial || promotion,
                "creation request was not durably persisted"
            );
        }
        self.create_requests
            .lock()
            .unwrap()
            .push(spec.request_id.map(str::to_owned));
        if *self.replay_creates.lock().unwrap()
            && let Some(request) = spec.request_id
            && let Some((original, id)) = self.create_ledger.lock().unwrap().get(request).cloned()
        {
            ensure!(original == payload, "create replay changed request payload");
            let catalog = self.sandboxes.lock().unwrap();
            ensure!(
                catalog
                    .get(spec.name)
                    .is_some_and(|(current, _)| current == &id),
                "original admitted resource is unavailable"
            );
            return Ok(Admitted {
                sandbox_id: id,
                start_image: self.start_image.lock().unwrap().clone(),
            });
        }
        if *self.ambiguous_create.lock().unwrap()
            && !*self.ambiguous_create_allocates.lock().unwrap()
        {
            bail!("ambiguous create response");
        }
        if *self.create_uncertain.lock().unwrap() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::failed_precondition(
                    "request is admitted but has no confirmed replayable success; \
                     reconcile effects before starting a new request",
                ),
            ));
        }
        if self.create_denied.lock().unwrap().contains(spec.name) {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::permission_denied("sandbox access denied"),
            ));
        }
        if *self.create_refused.lock().unwrap() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::failed_precondition(
                    "request has no confirmed replayable success: \
                     sandbox has no schedulable capacity",
                ),
            ));
        }
        let id = format!("{}-id", spec.name);
        let phase = self.admitted_phase.lock().unwrap().unwrap_or_else(|| {
            if *self.create_fails.lock().unwrap() {
                Phase::Failed
            } else {
                Phase::Ready
            }
        });
        let mut sandboxes = self.sandboxes.lock().unwrap();
        ensure!(
            !sandboxes.contains_key(spec.name),
            "sandbox '{}' already exists",
            spec.name
        );
        sandboxes.insert(spec.name.to_owned(), (id.clone(), phase));
        if let Some(request) = spec.request_id {
            self.create_ledger
                .lock()
                .unwrap()
                .insert(request.to_owned(), (payload, id.clone()));
        }
        if let Some(path) = self.fail_save_after_admission.lock().unwrap().take() {
            std::fs::create_dir(path)?;
        }
        ensure!(
            !*self.ambiguous_create.lock().unwrap(),
            "ambiguous create response"
        );
        Ok(Admitted {
            sandbox_id: id,
            start_image: self.start_image.lock().unwrap().clone(),
        })
    }
    async fn create(&self, authority: &Authority, spec: &Create<'_>) -> Result<Sandbox> {
        let (sandbox, _) = self.create_with_start_image(authority, spec).await?;
        Ok(sandbox)
    }
    async fn create_with_start_image(
        &self,
        authority: &Authority,
        spec: &Create<'_>,
    ) -> Result<(Sandbox, Option<Value>)> {
        let admitted = self.admit_create(authority, spec).await?;
        let sandbox = self
            .sandbox(authority, spec.name)
            .await?
            .context("admitted sandbox absent")?;
        ensure!(
            sandbox.id == admitted.sandbox_id,
            "admitted sandbox identity changed"
        );
        if sandbox.trouble == Some(placement::Trouble::Quota) {
            return Err(capacity::disk_wait());
        }
        // Access's readiness wait settles on a sandbox no node takes yet.
        if sandbox.unschedulable {
            return Err(backoff::no_capacity("OpenShell readiness wait returned"));
        }
        ensure!(
            sandbox.phase == Phase::Ready,
            "OpenShell sandbox failed readiness"
        );
        Ok((sandbox, admitted.start_image))
    }
    async fn start(&self, _: &Authority, name: &str, id: &str) -> Result<()> {
        if let Some(path) = self.expected_create_state.lock().unwrap().as_ref() {
            let records: BTreeMap<String, Record> = serde_json::from_slice(&std::fs::read(path)?)?;
            for intent in records
                .values()
                .filter_map(|record| record.promotion.as_ref())
                .filter(|intent| intent.target_name == name)
            {
                ensure!(
                    intent.target_id.as_deref() == Some(id),
                    "admitted target identity was not persisted before readiness"
                );
            }
        }
        self.log(format!("start {name}"));
        if self.unschedulable_starts.lock().unwrap().contains(name) {
            *self.asleep.lock().unwrap() = false;
            return Err(backoff::no_capacity("OpenShell readiness wait returned"));
        }
        let refused = self.start_errors.lock().unwrap().get(name).cloned();
        if let Some((phase, status)) = refused {
            self.set(name, id, phase)?;
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &status,
            ));
        }
        let gate = self.start_gates.lock().unwrap().get(name).cloned();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let transition = self.start_transition.lock().unwrap().take();
        let transitioned = transition.is_some();
        if let Some(state) = transition {
            self.sandboxes
                .lock()
                .unwrap()
                .insert(name.to_owned(), state);
        }
        let failed =
            self.sandboxes.lock().unwrap().get(name) == Some(&(id.to_owned(), Phase::Failed));
        if transitioned || (failed && *self.error_needs_stop.lock().unwrap()) {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::failed_precondition(
                    "sandbox must be Stopped, Suspended, Completed, or a failed main-process \
                     Error to start (current phase: Error); stop the sandbox before retrying start",
                ),
            ));
        }
        if *self.start_refused.lock().unwrap() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::internal(
                    "start sandbox failed: isolated guest operation failed; inspect adapter logs",
                ),
            ));
        }
        if *self.start_fails.lock().unwrap() {
            self.set(name, id, Phase::Failed)?;
            if *self.start_fails_unanswered.lock().unwrap() {
                *self.unreachable.lock().unwrap() = true;
            }
            bail!("OpenShell sandbox failed readiness");
        }
        self.set(name, id, Phase::Ready)?;
        if std::mem::take(&mut *self.start_commit_lost.lock().unwrap()) {
            bail!("start committed but its reply was lost");
        }
        Ok(())
    }
    async fn stop(&self, _: &Authority, name: &str, id: &str) -> Result<Sandbox> {
        self.log(format!("stop {name}"));
        if let Some((new_id, phase, code)) = self.stop_transition.lock().unwrap().take() {
            self.sandboxes
                .lock()
                .unwrap()
                .insert(name.to_owned(), (new_id, phase));
            return Err(crate::openshell::rpc::status_error(
                "OpenShell stop returned",
                &tonic::Status::new(code, "stop was refused"),
            ));
        }
        if self.stop_denied_names.lock().unwrap().contains(name) {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell stop returned",
                &tonic::Status::permission_denied("stop denied"),
            ));
        }
        if self.stop_unavailable_once.lock().unwrap().remove(name) {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell stop returned",
                &tonic::Status::unavailable("gateway restarting"),
            ));
        }
        if *self.stop_refused.lock().unwrap() {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell stop returned",
                &tonic::Status::resource_exhausted("rate limit"),
            ));
        }
        let gate = self
            .stop_gates
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .or_else(|| self.stop_gate.lock().unwrap().clone());
        if let Some(gate) = gate {
            gate.notified().await;
        }
        self.set(name, id, Phase::Stopped)?;
        let (id, phase) = self
            .stop_observation
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| (id.to_owned(), Phase::Stopped));
        Ok(Sandbox {
            id,
            phase,
            unschedulable: false,
            asleep: false,
            coming_up: false,
            trouble: None,
        })
    }
    async fn delete(&self, _: &Authority, name: &str, _: &str) -> Result<()> {
        self.admit()?;
        self.log(format!("delete {name}"));
        let gate = self.delete_gates.lock().unwrap().get(name).cloned();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        while self.streams.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        ensure!(
            !*self.delete_fails.lock().unwrap(),
            "previous driver operation is still pending; retry and deletion are blocked"
        );
        self.sandboxes.lock().unwrap().remove(name);
        self.staged_targets.lock().unwrap().remove(name);
        Ok(())
    }
    async fn delete_with_request(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        request_id: &str,
    ) -> Result<()> {
        if let Some(path) = self.expected_delete_state.lock().unwrap().as_ref() {
            let records: BTreeMap<String, Record> = serde_json::from_slice(&std::fs::read(path)?)?;
            let saved = records
                .values()
                .filter_map(|record| record.pending_deletion.as_ref())
                .find(|attempt| attempt.name == name && attempt.sandbox_id == id)
                .context("cleanup intent was not persisted before placement")?;
            ensure!(
                saved.request_id == request_id && !saved.acknowledged,
                "submitted cleanup differs from pending journal"
            );
        }
        self.delete_requests
            .lock()
            .unwrap()
            .push(request_id.to_owned());
        let gate = self.delete_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if *self.delete_transport_fails.lock().unwrap() {
            self.log(format!("delete {name}"));
            bail!("OpenShell request timed out");
        }
        if *self.delete_rejected.lock().unwrap() {
            self.log(format!("delete {name}"));
            return Err(crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::failed_precondition("REQUEST_OUTCOME_UNCERTAIN"),
            ));
        }
        if *self.delete_pending.lock().unwrap() {
            self.log(format!("delete {name}"));
            return Ok(());
        }
        self.delete(authority, name, id).await
    }
    async fn exec(
        &self,
        _: &Authority,
        name: &str,
        id: &str,
        command: Vec<String>,
        stdin: Vec<u8>,
    ) -> Result<()> {
        ensure!(
            command.first().map(String::as_str) != Some("docker")
                || !*self.docker_cli_missing.lock().unwrap(),
            "docker: command not found"
        );
        if command
            .get(4)
            .is_some_and(|value| value.starts_with(&promotion::definitions_snapshot("")))
        {
            let restore = command[2].starts_with("test -f");
            self.log(format!(
                "{} definitions {name}",
                if restore { "restore" } else { "save" }
            ));
            ensure!(
                !restore || !*self.restore_definitions_fails.lock().unwrap(),
                "definition restore failed"
            );
        }
        if command.get(1).is_some_and(|value| value == "thaw") {
            if let Some(status) = self.thaw_refused.lock().unwrap().as_ref() {
                return Err(crate::openshell::rpc::status_error(
                    "OpenShell access returned",
                    status,
                ));
            }
            ensure!(
                self.sandboxes.lock().unwrap().get(name) == Some(&(id.to_owned(), Phase::Ready)),
                "thaw requires a running verified source"
            );
            self.log(format!("thaw {name}"));
        }
        ensure!(
            !command.get(1).is_some_and(|value| value == "quiesce"),
            "quiescence and export must share one admitted execution"
        );
        if command.get(1).map(String::as_str) == Some("provider-environment")
            && command.get(2).map(String::as_str) != Some("--hosted-coding")
        {
            let logged = self.calls.lock().unwrap().len();
            self.published_references
                .lock()
                .unwrap()
                .push((name.to_owned(), logged));
        }
        if command.get(2).map(String::as_str) == Some("--hosted-coding") {
            self.log(format!("hosted coding {name} {}", command[3]));
            ensure!(
                !*self.hosted_coding_refused.lock().unwrap(),
                "usage: provider-environment [--codex-account ID]"
            );
        }
        // `place_docker_gate` writes what docker does in the sandbox.
        if command
            .get(2)
            .is_some_and(|script| script.contains("/sandbox/.system-minion/docker.part"))
        {
            self.docker_gates
                .lock()
                .unwrap()
                .push(format!("{name} {}", String::from_utf8_lossy(&stdin)));
        }
        if command == ["/bin/rm", "-rf", BOOT] {
            self.log(format!("clear boot {name}"));
        }
        // `wind_down` runs `sh -c <script> coding-wind-down <generation>`.
        if command.get(3).map(String::as_str) == Some("coding-wind-down") {
            self.log(format!("wind down {name} {}", command[4]));
        }
        // `upload` runs `sh -c <script> upload <remote>` with the bytes on stdin.
        if command.get(3).map(String::as_str) == Some("upload") {
            if *self.upload_denied.lock().unwrap() {
                self.log(format!("upload denied {name}"));
                return Err(crate::openshell::rpc::status_error(
                    "OpenShell access returned",
                    &tonic::Status::permission_denied("upload denied"),
                ));
            }
            if let Some(status) = self.uploads_declined.lock().unwrap().pop() {
                self.log(format!("upload declined {name}"));
                return Err(crate::openshell::rpc::status_error(
                    "OpenShell execution returned",
                    &status,
                ));
            }
            self.uploads
                .lock()
                .unwrap()
                .push((command[4].clone(), stdin));
        }
        Ok(())
    }
    async fn forward(
        &self,
        _: &Authority,
        _: &str,
        _: &str,
        _: u16,
        input: adam::BoxStream<'static, bytes::Bytes>,
    ) -> Result<Inbound> {
        if *self.forward_keeps_alive.lock().unwrap() {
            let open = OpenStream::new(&self.streams);
            return Ok(Box::pin(futures::stream::unfold(
                (input, open),
                |(mut input, open)| async move {
                    if futures::StreamExt::next(&mut input).await.is_none() {
                        std::future::pending::<()>().await;
                    }
                    let answer = bytes::Bytes::from_static(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
                    );
                    Some((Ok(answer), (input, open)))
                },
            )));
        }
        if self.forward_health {
            return Ok(Box::pin(futures::stream::once(async {
                Ok(bytes::Bytes::from_static(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                ))
            })));
        }
        bail!("the eval opens no sandbox connections")
    }
}

/// Counts one open connection into a sandbox until it is dropped.
struct OpenStream(Arc<std::sync::atomic::AtomicUsize>);

impl OpenStream {
    fn new(streams: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        streams.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(streams.clone())
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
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
        // Studio copies every transcript before an image update unless a test says otherwise.
        system
            .register(
                Mock::given(method("POST"))
                    .and(path(LIFECYCLE))
                    .and(body_partial_json(
                        json!({"action": "workspace_transcripts_sync"}),
                    ))
                    .respond_with(
                        ResponseTemplate::new(200)
                            .set_body_json(json!({"synced": true, "unsynced": []})),
                    )
                    .with_priority(10),
            )
            .await;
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

/// An owner over the records of one that was just dropped, as after a restart.
fn reopened(config: Config, placement: Arc<Scripted>) -> Owner {
    crate::test_locks::wait_until_free(&config.root.join("owner.lock"));
    Owner::with_placement(config, placement, route::Routes::default()).unwrap()
}

async fn complete_promotions(h: &mut Harness, work: &Value) -> Result<()> {
    if h.owner.promotions.is_empty() {
        return Ok(());
    }
    let key = if work["kind"] == "workspace" {
        workspace_key(text(work, "projectId")?)
    } else {
        text(work, "threadId")?.to_owned()
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.owner.promotions.contains_key(&key) {
            h.owner.settle_promotion(work, &key).await?;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        Ok(())
    })
    .await
    .context("promotion did not finish")?
}

async fn provision_workspace_complete(h: &mut Harness, work: &Value) -> Result<()> {
    h.owner.provision_workspace(work).await?;
    complete_promotions(h, work).await
}

async fn converge_complete(h: &mut Harness, work: &Value) -> Result<()> {
    h.owner.converge(work).await?;
    complete_promotions(h, work).await
}

fn config(root: &Path, system: &str, identity: &Path) -> Config {
    let policy = system_sandbox_placement_policy::SandboxPolicy::parse("version: 1\n").unwrap();
    Config {
        workspace_image_revision: None,
        sandbox_agent: None,
        retain_replaced_workspaces: false,
        step_up_runtimes: Vec::new(),
        thread_sizes: vec![
            super::delivery::size::Size::Standard,
            super::delivery::size::Size::Large,
        ],
        root: root.to_owned(),
        sandbox_access: "http://127.0.0.1:1".into(),
        sandbox_workspace: "eval".into(),
        sandbox_access_ca: None,
        policy: policy.clone(),
        workspace_policy: policy,
        standard_policy: None,
        standard_workspace_policy: None,
        model_provider: None,
        system_url: system.to_owned(),
        ingress_listen: "127.0.0.1:0".parse().unwrap(),
        ingress_url: "http://127.0.0.1:1".into(),
        vault_dir: root.join("oauth-vault"),
        first_port: free_port(),
        relay_first_port: free_port(),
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

async fn start_statuses(system: &MockServer) -> Vec<Value> {
    system
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .filter(|body| body["action"] == "workspace_start_status")
        .collect()
}

#[tokio::test]
async fn untagged_capacity_reports_failure() {
    let harness = Harness::holding(
        Held::Nothing,
        None,
        vec![lifecycle("workspace_start_status", 200)],
    )
    .await;
    *harness.placement.create_refused.lock().unwrap() = true;
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"environments":[{
                "kind":"workspace","projectId":"project-1","organizationId":"org-1",
                "want":"run","phase":"requested","generation":0
            }]})),
        )
        .mount(&harness.system)
        .await;
    let Harness {
        owner,
        placement,
        system,
        _identity,
        _root,
    } = harness;
    let task = tokio::spawn(owner.run());
    tokio::time::sleep(Duration::from_millis(700)).await;
    task.abort();
    let _ = task.await;
    let statuses = start_statuses(&system).await;
    let failed = statuses
        .iter()
        .find(|body| body["status"] == "failed")
        .expect("refused create must publish failure without activating a generation");
    assert_eq!(failed["generation"], 0);
    assert_eq!(failed["phase"], "requested");
    assert_eq!(failed["failureClass"], "startup_failed");
    let retry =
        chrono::DateTime::parse_from_rfc3339(failed["nextAttemptAt"].as_str().unwrap()).unwrap();
    assert!(retry > chrono::Utc::now());
    assert_eq!(
        placement
            .calls()
            .iter()
            .filter(|call| call.starts_with("create "))
            .count(),
        1
    );
    let journal = std::fs::read_to_string(_root.path().join("owner-journal.jsonl")).unwrap();
    let failure = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|entry| entry["event"] == "failed" && entry["subject"] == "project-1")
        .expect("untagged capacity wording is journaled as a failure");
    let reason = failure["error"].as_str().unwrap();
    assert!(reason.contains("sandbox has no schedulable capacity"));
    let elapsed = failure["retryAfterMs"].as_u64().unwrap();
    assert!((2500..5000).contains(&elapsed), "{failure}");
    assert!(!failed.to_string().contains("replayable"));
}

#[tokio::test]
async fn capacity_wait_stays_starting() {
    let mut harness = Harness::holding(
        Held::Nothing,
        None,
        vec![
            lifecycle("workspace_start_status", 200),
            lifecycle("workspace_ready", 200),
        ],
    )
    .await;
    *harness.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    *harness.placement.unschedulable.lock().unwrap() = true;
    std::fs::write(harness.owner.config.root.join("execution.json"), b"{}").unwrap();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"workspace_activate"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "bindingId":BINDING_4,"key":concat!("test-generation-", "key-with-at-least-32-bytes"),
            "systemPrincipal":{"issuer":"https://issuer.example","subject":"system"},
            "agentPrincipal":{"issuer":"https://issuer.example","subject":"agent"}
        })))
        .mount(&harness.system)
        .await;
    let desired_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reads = desired_reads.clone();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(move |_: &wiremock::Request| {
            let poll = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let environments = if poll.is_multiple_of(2) {
                json!([{
                    "kind":"workspace","projectId":"project-1","organizationId":"org-1",
                    "want":"run","phase":"requested","generation":0
                }])
            } else {
                json!([])
            };
            ResponseTemplate::new(200).set_body_json(json!({"environments":environments}))
        })
        .mount(&harness.system)
        .await;
    drive_owner_to_poll(&mut harness.owner, &desired_reads, 2).await;
    assert!(!harness.owner.backoff.ready("project-1", Instant::now()));
    let sandbox = {
        let mut sandboxes = harness.placement.sandboxes.lock().unwrap();
        let (id, phase) = sandboxes.get_mut("tw-project1").unwrap();
        assert_eq!(*phase, Phase::Provisioning);
        *phase = Phase::Ready;
        id.clone()
    };
    let sandbox_lookups = &harness.placement.sandbox_authorities;
    sandbox_lookups.lock().unwrap().clear();
    *harness.placement.unschedulable.lock().unwrap() = false;
    harness.owner.backoff.elapse("project-1");
    drive_owner_to_poll(&mut harness.owner, &desired_reads, 4).await;

    let activated = harness.sent("workspace_activate").await;
    assert_eq!(activated.len(), 1);
    assert_eq!(activated[0]["sandboxId"], sandbox);
    let calls = harness.placement.calls();
    let mut creates = calls.iter().filter(|call| call.starts_with("create "));
    assert_eq!(
        creates.next().map(String::as_str),
        Some("create tw-project1")
    );
    assert!(creates.next().is_none());
    let looked_up = sandbox_lookups
        .lock()
        .unwrap()
        .iter()
        .any(|(name, _)| name == "tw-project1");
    assert!(looked_up);

    confirm_workspace_ready(&mut harness, "tw-project1", &sandbox, 1).await;
    let expected = json!({"action":"workspace_start_status","projectId":"project-1",
        "generation":0,"phase":"requested","status":"starting"});
    assert_eq!(
        start_statuses(&harness.system).await,
        [expected.clone(), expected]
    );
}

async fn confirm_workspace_ready(
    harness: &mut Harness,
    name: &str,
    sandbox: &str,
    generation: u64,
) {
    let key = workspace_key("project-1");
    let agent = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/eve/v1/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&agent)
        .await;
    let mut binding = served(BINDING_4, generation);
    binding["sandboxId"] = json!(sandbox);
    binding["sandboxName"] = json!(name);
    *harness.placement.serving.lock().unwrap() = Some(binding);
    let ready = harness.owner.booting[&key].ready.clone();
    harness
        .owner
        .await_ready(&key, agent.address().port(), ready, None);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !harness.owner.booting[&key].probe.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the same sandbox must become ready");
    harness.owner.settle_boots().await;
    let ready = harness.sent("workspace_ready").await;
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["generation"], generation);
}

#[tokio::test]
async fn suspended_replacement_recovers_after_capacity_wait() {
    for still_waiting in [false, true] {
        let mut h = Harness::thread(None, vec![lifecycle("workspace_ready", 200)]).await;
        let (key, mut wake) = activated_workspace(&mut h).await;
        wake["generation"] = json!(3);
        wake["phase"] = json!("suspended");
        wake["sandboxName"] = json!("tw-project1");
        *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
        *h.placement.unschedulable.lock().unwrap() = true;
        // The old sandbox vanished. Access admitted its replacement but no node is ready.
        h.owner.converge(&wake).await.unwrap();
        complete_workspace_steps(&mut h, &wake).await.unwrap_err();
        let pending = h.owner.store.get(&key).unwrap().clone();
        assert!(pending.sandbox_id.is_none());
        assert_eq!(pending.replaced.last().unwrap()["sandboxId"], SANDBOX);
        let name = &pending.name;
        if still_waiting {
            h.owner.converge(&wake).await.unwrap_err();
            assert!(h.owner.store.get(&key).unwrap().sandbox_id.is_some());
        }
        let sandbox = {
            let mut sandboxes = h.placement.sandboxes.lock().unwrap();
            let (id, phase) = sandboxes.get_mut(name).unwrap();
            *phase = Phase::Ready;
            id.clone()
        };
        *h.placement.unschedulable.lock().unwrap() = false;
        h.owner.converge(&wake).await.unwrap();
        let activations = h.sent("workspace_activate").await;
        assert_eq!(activations.len(), 1);
        assert_eq!(activations[0]["sandboxId"], sandbox);
        confirm_workspace_ready(&mut h, name, &sandbox, 4).await;
        let current = h.owner.store.get(&key).unwrap();
        assert_eq!(current.creation_request_id, pending.creation_request_id);
        assert_eq!(current.sandbox_id.as_deref(), Some(sandbox.as_str()));
        assert_eq!(current.replaced.last().unwrap()["sandboxId"], SANDBOX);
        let calls = h.placement.calls();
        assert_eq!(calls.iter().filter(|c| c.starts_with("create ")).count(), 1);
        assert!(!calls.iter().any(|c| c.starts_with("delete ")));
    }
}

#[tokio::test]
async fn suspended_replacement_requires_the_same_predecessor_and_launch() {
    let mut h = Harness::thread(None, vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    let mut wake = active_workspace();
    wake["phase"] = json!("suspended");
    wake["sandboxName"] = json!("tw-project1");
    let authority = workspace_authority(&wake, h.owner.config.runtime()).unwrap();
    h.owner
        .store
        .update(&key, |r| Record {
            authority: Some(authority),
            generation: None,
            ..r
        })
        .unwrap();
    for (field, value) in [
        ("sandboxName", json!("other")),
        ("sandboxId", json!("other")),
        ("generation", json!(2)),
        ("organizationId", json!("other")),
    ] {
        let mut stale = wake.clone();
        stale[field] = value;
        h.owner.converge(&stale).await.unwrap_err();
    }
    h.owner
        .store
        .update(&key, |r| Record {
            creation_request_id: None,
            ..r
        })
        .unwrap();
    h.owner.converge(&wake).await.unwrap_err();
    assert!(h.placement.calls().is_empty());
    assert!(h.placement.sandbox_authorities.lock().unwrap().is_empty());
    assert!(h.sent("workspace_activate").await.is_empty());
}

async fn drive_owner_to_poll(
    owner: &mut Owner,
    reads: &std::sync::atomic::AtomicUsize,
    target: usize,
) {
    let polled = async {
        while reads.load(std::sync::atomic::Ordering::SeqCst) < target {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        biased;
        result = tokio::time::timeout(Duration::from_secs(3), polled) => {
            result.expect("owner must complete a desired-state pass");
        }
        result = owner.converge_forever() => panic!("owner stopped: {result:?}"),
    }
}

#[tokio::test]
async fn workspace_denied_lookup_retries_failure_publication_while_parked() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    standard_workspace(&mut h);
    *h.placement.lookup_denied.lock().unwrap() = true;
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(
            json!({"action":"workspace_start_status","status":"failed"}),
        ))
        .respond_with(move |_: &wiremock::Request| {
            let attempt = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(if attempt == 0 { 503 } else { 200 }).set_body_json(json!({}))
        })
        .mount(&h.system)
        .await;
    lifecycle("workspace_start_status", 200)
        .with_priority(10)
        .mount(&h.system)
        .await;
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"environments":[env]})))
        .mount(&h.system)
        .await;
    let Harness {
        owner,
        placement,
        system,
        _identity,
        _root,
    } = h;
    let task = tokio::spawn(owner.run());
    tokio::time::sleep(Duration::from_millis(900)).await;
    task.abort();
    let _ = task.await;
    assert!(
        attempts.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "publication must reconcile even when provider work is parked"
    );
    let statuses = start_statuses(&system).await;
    let failed = statuses
        .iter()
        .find(|body| body["status"] == "failed")
        .unwrap();
    assert_eq!(failed["failureClass"], "access_denied");
    assert!(failed["nextAttemptAt"].is_null());
    assert_eq!(
        statuses
            .iter()
            .filter(|body| body["status"] == "starting")
            .count(),
        1
    );
    assert!(placement.calls().is_empty());
}

#[tokio::test]
async fn workspace_capacity_refusal_retains_identity_without_create_or_start_churn() {
    let mut h = Harness::thread(Some(Phase::Other), vec![]).await;
    let key = standard_workspace(&mut h);
    *h.placement.unschedulable.lock().unwrap() = true;
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    for _ in 0..2 {
        let error = h.owner.converge(&env).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<tonic::Status>().unwrap().code(),
            tonic::Code::ResourceExhausted
        );
    }
    assert_eq!(
        h.owner.store.get(&key).unwrap().sandbox_id.as_deref(),
        Some(SANDBOX)
    );
    assert!(
        h.owner
            .replaceable(&key, anyhow::anyhow!("start awaits capacity"))
            .await
            .is_err()
    );
    assert!(h.placement.calls().is_empty());
}

/// Test Instance 2, 14 Nov 2026: a delivery thread's new sandbox waited about 5 s
/// while the scheduler made room for it. The owner restarted it, the provisioning
/// sandbox refused the stop, and the owner deleted it and created another, eight
/// times, 85 s and eight disks, before one was placed at once.
#[tokio::test]
async fn thread_capacity_refusal_retains_identity_without_delete_or_create_churn() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut first = desired("run", "requested");
    first["generation"] = json!(0);
    let id = format!("{NAME}-id");
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    *h.placement.unschedulable.lock().unwrap() = true;
    // The launch's readiness wait settles on the brief wait for a node, and a
    // provisioning sandbox refuses a stop.
    *h.placement.stop_transition.lock().unwrap() = Some((
        id.clone(),
        Phase::Provisioning,
        tonic::Code::FailedPrecondition,
    ));
    for _ in 0..2 {
        let error = h.owner.converge(&first).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<tonic::Status>().unwrap().code(),
            tonic::Code::ResourceExhausted
        );
    }
    assert_eq!(h.placement.calls(), [format!("create {NAME}")]);
    // A node takes it: the same sandbox is waited on until it is ready.
    *h.placement.unschedulable.lock().unwrap() = false;
    let _ = h.owner.converge(&first).await;
    assert_eq!(
        h.placement.calls(),
        [format!("create {NAME}"), format!("start {NAME}")],
        "no stop, no delete, no second create"
    );
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.name, NAME);
    assert_eq!(record.sandbox_id.as_deref(), Some(id.as_str()));
    assert!(record.replaced.is_empty());
    let activations = h.sent("activate").await;
    assert_eq!(activations.len(), 1, "it boots once ready");
    assert_eq!(activations[0]["sandboxId"], id);
}

#[tokio::test]
async fn disk_quota_wait_reuses_the_admitted_sandbox_without_a_stop_or_delete() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut first = desired("run", "requested");
    first["generation"] = json!(0);
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::Quota);
    for _ in 0..3 {
        let error = h.owner.converge(&first).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<capacity::Full>(),
            Some(&capacity::Full::Disk)
        );
    }
    assert_eq!(h.placement.calls(), [format!("create {NAME}")]);
    let id = format!("{NAME}-id");
    assert_eq!(
        h.owner.store.records[THREAD].sandbox_id.as_deref(),
        Some(id.as_str())
    );
    *h.placement.trouble.lock().unwrap() = None;
    let _ = h.owner.converge(&first).await;
    assert_eq!(
        h.placement.calls(),
        [format!("create {NAME}"), format!("start {NAME}")]
    );
    assert_eq!(h.sent("activate").await[0]["sandboxId"], id);
}

/// Studio asks again for the environment of a thread whose sandbox the owner deleted when it
/// retired it: completed work that starts again to resolve a conflict with its base branch.
/// The owner kept nothing of the retired thread, so it creates a new sandbox, named for the
/// next generation, and activates that generation.
#[tokio::test]
async fn a_retired_thread_requested_again_starts_its_next_generation_in_a_new_sandbox() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut again = desired("run", "requested");
    again["generation"] = json!(2);
    again["sandboxId"] = Value::Null;
    again["sandboxName"] = Value::Null;
    let _ = h.owner.converge(&again).await;
    let name = format!("{NAME}-3");
    assert_eq!(
        h.placement.calls().first(),
        Some(&format!("create {name}")),
        "no earlier sandbox name is reused"
    );
    let activations = h.sent("activate").await;
    assert_eq!(activations.len(), 1);
    assert_eq!(activations[0]["generation"], 3);
    assert_eq!(activations[0]["sandboxName"], name);
    assert_eq!(activations[0]["sandboxId"], format!("{name}-id"));
}

/// A suspended thread that wakes into a pool still making room for its own sandbox waits for
/// it as a first launch does: no stop, no delete, so its files survive (`recover`).
#[tokio::test]
async fn a_waking_thread_waits_for_its_own_sandbox_to_be_placed() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut first = desired("run", "requested");
    first["generation"] = json!(0);
    let id = format!("{NAME}-id");
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    *h.placement.unschedulable.lock().unwrap() = true;
    *h.placement.stop_transition.lock().unwrap() = Some((
        id.clone(),
        Phase::Provisioning,
        tonic::Code::FailedPrecondition,
    ));
    assert!(h.owner.converge(&first).await.is_err());
    // It booted once and was suspended; its wake finds the pool scaling again.
    h.owner
        .store
        .update(THREAD, |r| Record {
            generation: Some(1),
            ..r
        })
        .unwrap();
    let mut wake = desired("run", "suspended");
    wake["generation"] = json!(1);
    let _ = h.owner.converge(&wake).await;
    assert_eq!(
        h.placement.calls(),
        [format!("create {NAME}")],
        "no stop, no delete, no second create"
    );
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.sandbox_id.as_deref(), Some(id.as_str()));
    assert!(record.replaced.is_empty());
}

/// A launch that waits for a node keeps its place however long that takes. One that never
/// booted and stays starting on its node holds nobody's files: it is replaced.
#[tokio::test]
async fn a_launch_past_its_startup_window_is_replaced_and_one_without_a_node_is_not() {
    for unschedulable in [true, false] {
        let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
        let mut first = desired("run", "requested");
        first["generation"] = json!(0);
        let id = format!("{NAME}-id");
        *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
        *h.placement.unschedulable.lock().unwrap() = true;
        assert!(h.owner.converge(&first).await.is_err());
        h.owner
            .store
            .update(THREAD, |r| Record {
                sandbox_id: Some(id.clone()),
                ..r
            })
            .unwrap();
        *h.placement.unschedulable.lock().unwrap() = unschedulable;
        let (since, window) = if unschedulable {
            (&mut h.owner.unschedulable_since, CAPACITY_WINDOW)
        } else {
            (&mut h.owner.starting_since, STARTUP_WINDOW)
        };
        since.insert(
            THREAD.into(),
            Instant::now() - window - Duration::from_secs(1),
        );
        *h.placement.stop_transition.lock().unwrap() = Some((
            id.clone(),
            Phase::Provisioning,
            tonic::Code::FailedPrecondition,
        ));
        let _ = h.owner.converge(&first).await;
        if unschedulable {
            assert_eq!(h.placement.calls(), [format!("create {NAME}")]);
            assert_eq!(h.owner.store.records[THREAD].name, NAME);
            continue;
        }
        assert_eq!(
            h.placement.calls(),
            [
                format!("create {NAME}"),
                format!("stop {NAME}"),
                format!("delete {NAME}"),
                "create tm-thread1-1".into()
            ]
        );
        let record = &h.owner.store.records[THREAD];
        assert_eq!(record.name, "tm-thread1-1");
        assert_eq!(record.replaced.len(), 1);
    }
}

/// A launch whose resumed wait failed is taken over by the restart path: its first
/// boot gets the whole startup window, not what the failed wait left of it.
#[tokio::test]
async fn a_failed_launch_wait_leaves_no_window_for_the_first_boot() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut first = desired("run", "requested");
    first["generation"] = json!(0);
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    assert!(h.owner.converge(&first).await.is_err());
    // The resumed wait ends with the sandbox failed.
    *h.placement.start_fails.lock().unwrap() = true;
    assert!(h.owner.converge(&first).await.is_err());
    assert!(
        h.owner.starting_since.contains_key(THREAD),
        "the launch waited"
    );
    // The restart path takes it over and boots it.
    *h.placement.start_fails.lock().unwrap() = false;
    let _ = h.owner.converge(&first).await;
    assert_eq!(h.sent("activate").await.len(), 1, "the first boot began");
    assert!(
        !h.owner.starting_since.contains_key(THREAD),
        "no startup window is left from the launch"
    );
}

/// a hosted team, 2026-11-13: a new workspace waited 87 s for a node. When it was
/// ready the owner stopped and started it, 83 s more, before its first boot.
#[tokio::test]
async fn a_workspace_that_waited_for_a_node_has_its_first_boot_without_a_reboot() {
    for booted in [false, true] {
        // Activation is where the eval stops: booting needs a real agent.
        let mocks = vec![lifecycle("workspace_activate", 409)];
        let mut h = Harness::thread(Some(Phase::Ready), mocks).await;
        let key = standard_workspace(&mut h);
        if !booted {
            h.owner
                .store
                .update(&key, |r| Record {
                    generation: None,
                    ..r
                })
                .unwrap();
        }
        let mut env = active_workspace();
        env["phase"] = json!("lost");
        // The node has arrived and the sandbox is ready.
        let _ = h.owner.converge(&env).await;
        let activations = h.sent("workspace_activate").await;
        if booted {
            // Its entry consumed a boot: the reboot step comes first.
            assert!(activations.is_empty(), "{activations:?}");
        } else {
            assert_eq!(activations.len(), 1, "boots at once");
            assert_eq!(activations[0]["sandboxId"], SANDBOX);
            assert!(h.placement.calls().is_empty(), "no stop and no start");
        }
    }
}

#[tokio::test]
async fn workspace_failure_is_cleared_only_when_backoff_allows_a_real_attempt() {
    let h = Harness::holding(
        Held::Nothing,
        None,
        vec![lifecycle("workspace_start_status", 200)],
    )
    .await;
    *h.placement.create_refused.lock().unwrap() = true;
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"environments":[{
                "kind":"workspace","projectId":"project-1","organizationId":"org-1",
                "want":"run","phase":"requested","generation":0
            }]})),
        )
        .mount(&h.system)
        .await;
    let Harness {
        owner,
        system,
        _identity,
        _root,
        ..
    } = h;
    let task = tokio::spawn(owner.run());
    tokio::time::sleep(Duration::from_millis(800)).await;
    let initial = start_statuses(&system).await;
    assert_eq!(
        initial
            .iter()
            .filter(|body| body["status"] == "starting")
            .count(),
        1
    );
    let retry_at = initial
        .iter()
        .find(|body| body["status"] == "failed")
        .and_then(|body| body["nextAttemptAt"].as_str())
        .map(|value| chrono::DateTime::parse_from_rfc3339(value).unwrap())
        .expect("failed attempt publishes its actual retry time");
    tokio::time::sleep(Duration::from_millis(4800)).await;
    task.abort();
    let _ = task.await;
    let statuses = start_statuses(&system).await;
    let starts: Vec<_> = statuses
        .iter()
        .enumerate()
        .filter(|(_, body)| body["status"] == "starting")
        .collect();
    assert_eq!(starts.len(), 2, "polls must not clear a backed-off failure");
    let retried_failure = &statuses[starts[1].0 + 1];
    assert_eq!(retried_failure["status"], "failed");
    assert!(chrono::Utc::now() > retry_at);
}

#[tokio::test]
async fn workspace_readiness_failure_reports_against_observed_lost_phase() {
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![
            lifecycle("workspace_lost", 200),
            lifecycle("workspace_start_status", 200),
        ],
    )
    .await;
    let key = standard_workspace(&mut h);
    let probe = tokio::spawn(async {
        Err(anyhow::anyhow!(
            "agent readiness failed with private diagnostic"
        ))
    });
    while !probe.is_finished() {
        tokio::task::yield_now().await;
    }
    h.owner.booting.insert(
        key,
        Booting {
            probe,
            reservation: None,
            ready: Ready::Workspace {
                project: "project-1".into(),
                sandbox: SANDBOX.into(),
                generation: 3,
                binding: "binding-3".into(),
                started: Instant::now(),
            },
        },
    );
    h.owner.settle_boots().await;
    assert_eq!(h.sent("workspace_lost").await.len(), 1);
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"environments":[env]})))
        .mount(&h.system)
        .await;
    let Harness {
        owner,
        system,
        _identity,
        _root,
        ..
    } = h;
    let task = tokio::spawn(owner.run());
    tokio::time::sleep(Duration::from_millis(500)).await;
    task.abort();
    let _ = task.await;
    let statuses = start_statuses(&system).await;
    let failed = statuses
        .iter()
        .find(|body| body["status"] == "failed")
        .expect("readiness failure must be reconciled before provider backoff");
    assert_eq!(failed["phase"], "lost");
    assert_eq!(failed["generation"], 3);
    assert_eq!(failed["failureClass"], "startup_failed");
    assert!(!failed.to_string().contains("private diagnostic"));
}

#[tokio::test]
async fn workspace_post_activation_upload_denial_parks_the_activated_generation() {
    let h = Harness::holding(
        Held::Nothing,
        None,
        vec![
            lifecycle("workspace_start_status", 200),
            lifecycle("workspace_lost", 200),
        ],
    )
    .await;
    std::fs::write(h.owner.config.root.join("execution.json"), b"{}").unwrap();
    *h.placement.upload_denied.lock().unwrap() = true;
    let activated = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let did_activate = activated.clone();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"workspace_activate"})))
        .respond_with(move |_: &wiremock::Request| {
            did_activate.store(true, std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(json!({
                "bindingId":"00000000-0000-4000-8000-000000000003","key":concat!("test-generation-", "key-with-at-least-32-bytes"),
                "systemPrincipal":{"issuer":"https://issuer.example","subject":"system"},
                "agentPrincipal":{"issuer":"https://issuer.example","subject":"agent"}
            }))
        })
        .mount(&h.system)
        .await;
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(move |_: &wiremock::Request| {
            let booted = activated.load(std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(json!({"environments":[{
                "kind":"workspace","projectId":"project-1","organizationId":"org-1",
                "want":"run","phase":if booted { "starting" } else { "requested" },
                "generation":if booted { 1 } else { 0 }
            }]}))
        })
        .mount(&h.system)
        .await;
    let Harness {
        owner,
        placement,
        system,
        _identity,
        _root,
    } = h;
    let task = tokio::spawn(owner.run());
    tokio::time::sleep(Duration::from_millis(900)).await;
    task.abort();
    let _ = task.await;
    assert_eq!(
        placement
            .calls()
            .iter()
            .filter(|call| call.starts_with("upload denied "))
            .count(),
        1
    );
    let requests = system.received_requests().await.unwrap();
    assert!(
        !requests
            .iter()
            .filter(|request| request.method.as_str() == "POST" && request.url.path() == LIFECYCLE)
            .any(|request| {
                serde_json::from_slice::<Value>(&request.body).unwrap()["action"]
                    == "workspace_lost"
            }),
        "a denied boot must stay parked, not become an unfenced starting generation"
    );
    let statuses = start_statuses(&system).await;
    let failed = statuses
        .iter()
        .find(|body| body["status"] == "failed")
        .unwrap();
    assert_eq!(failed["generation"], 1);
    assert_eq!(failed["phase"], "starting");
    assert_eq!(failed["failureClass"], "access_denied");
    assert!(failed["nextAttemptAt"].is_null());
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
async fn a_deleting_sandbox_is_not_serving_but_is_not_absent() {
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
    assert_eq!(h.owner.losses(THREAD), 1, "recovery escalates on repeats");
}

/// A Ready sandbox with this owner's agent whose agent does not answer: `awaiting` is
/// what its bootstrap says.
async fn unanswered_delivered_agent(awaiting: Option<&'static str>) -> (Harness, MockServer) {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    let health = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/eve/v1/health"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&health)
        .await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.port = health.address().port();
            record.agent_digest = Some("a".repeat(64));
            record
        })
        .unwrap();
    h.owner.tunnels.insert(
        THREAD.to_owned(),
        [tokio::spawn(async {}), tokio::spawn(async {})],
    );
    *h.placement.awaiting.lock().unwrap() = awaiting;
    (h, health)
}

#[tokio::test]
async fn a_sandbox_restarted_outside_system_is_replaced_without_waiting_for_the_window() {
    // A gateway restart restarts the workload: the bootstrap waits for an agent again.
    let (mut h, _health) = unanswered_delivered_agent(Some("waiting")).await;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    let lost = h.sent("lost").await;
    assert_eq!(lost.len(), 1, "replaced at the first check: {lost:?}");
    assert_eq!(lost[0]["reason"], "sandbox restarted outside System");
    assert_eq!(
        h.owner.losses(THREAD),
        0,
        "not counted, as a stop outside System"
    );
}

#[tokio::test]
async fn an_agent_still_started_keeps_the_startup_window() {
    for awaiting in [Some("started"), Some("carried"), None] {
        let (mut h, _health) = unanswered_delivered_agent(awaiting).await;
        h.owner.converge(&desired("run", "active")).await.unwrap();
        assert!(
            h.sent("lost").await.is_empty(),
            "{awaiting:?}: the window has just opened"
        );
        assert!(h.owner.starting_since.contains_key(THREAD), "{awaiting:?}");
    }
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
async fn a_sandbox_waiting_for_a_node_is_not_lost_after_the_startup_window() {
    let mut h = Harness::thread(Some(Phase::Provisioning), vec![lifecycle("lost", 200)]).await;
    *h.placement.unschedulable.lock().unwrap() = true;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    expire_window(&mut h);
    h.owner.unschedulable_since.insert(
        THREAD.into(),
        Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
    );
    h.owner.next_check.clear();
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert!(h.sent("lost").await.is_empty(), "a scale-up is not a loss");
    assert_eq!(h.owner.losses(THREAD), 0);

    *h.placement.unschedulable.lock().unwrap() = false;
    h.owner.next_check.clear();
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert!(h.sent("lost").await.is_empty());
    assert!(
        h.owner.starting_since[THREAD].elapsed() < STARTUP_WINDOW,
        "the startup window opens once a node takes it"
    );
    assert!(!h.owner.unschedulable_since.contains_key(THREAD));
}

#[tokio::test]
async fn a_sandbox_without_a_node_is_lost_after_the_capacity_window() {
    let mut h = Harness::thread(Some(Phase::Provisioning), vec![lifecycle("lost", 200)]).await;
    *h.placement.unschedulable.lock().unwrap() = true;
    h.owner.converge(&desired("run", "active")).await.unwrap();
    h.owner.unschedulable_since.insert(
        THREAD.into(),
        Instant::now() - CAPACITY_WINDOW - Duration::from_secs(1),
    );
    h.owner.next_check.clear();
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(
        h.sent("lost").await[0]["reason"],
        "sandbox stayed unschedulable beyond the capacity window"
    );
    assert_eq!(
        h.owner.losses(THREAD),
        0,
        "no room is not the sandbox's fault"
    );
}

#[tokio::test]
async fn repeated_counted_losses_delay_the_next_boot_and_then_park_the_thread() {
    let mut h = Harness::thread(Some(Phase::Provisioning), vec![lifecycle("lost", 200)]).await;
    let record = h.owner.store.records.get(THREAD).cloned().unwrap();
    for loss in 1..backoff::MAX_LOSSES {
        h.owner
            .lose(THREAD, &record, 3, "agent did not answer", Loss::Counted)
            .await;
        assert!(
            !h.owner.backoff.ready(THREAD, Instant::now()),
            "loss {loss} waits before the next boot"
        );
        assert!(!h.owner.backoff.parked(THREAD, "\"run\":\"lost\":3"));
    }
    h.owner
        .lose(THREAD, &record, 3, "agent did not answer", Loss::Counted)
        .await;
    assert!(h.owner.backoff.parked(THREAD, "\"run\":\"lost\":3"));
    let reasons: Vec<_> = h.sent("lost").await;
    let last = reasons.last().unwrap()["reason"].as_str().unwrap();
    // Studio parses this exact wording (`stopped_restarting` in
    // `apps/studio/server/src/team_work/minion.rs`, pinned there too).
    assert_eq!(
        last,
        "restarts stopped after 8 failed tries; last cause: agent did not answer"
    );
    // An explicit change of state, such as a person's retry, starts it over.
    h.owner
        .backoff
        .resume_if_changed(THREAD, "\"run\":\"requested\":3");
    assert!(!h.owner.backoff.parked(THREAD, "\"run\":\"lost\":3"));
}

/// Studio parses the park reason's fixed prefix, so a long cause is what gets cut.
#[tokio::test]
async fn a_long_cause_never_cuts_the_park_prefix() {
    let mut h = Harness::thread(Some(Phase::Provisioning), vec![lifecycle("lost", 200)]).await;
    let record = h.owner.store.records.get(THREAD).cloned().unwrap();
    let cause = format!(
        "the agent stopped before it served: exit status 1: {}",
        "é".repeat(300)
    );
    for _ in 0..backoff::MAX_LOSSES {
        h.owner
            .lose(THREAD, &record, 3, &cause, Loss::Counted)
            .await;
    }
    let sent = h.sent("lost").await;
    let last = sent.last().unwrap()["reason"].as_str().unwrap();
    assert!(last.len() <= 200 && last.ends_with('…'), "{last}");
    assert!(
        last.starts_with(
            "restarts stopped after 8 failed tries; last cause: the agent stopped before it served"
        ),
        "{last}"
    );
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

#[tokio::test]
async fn disconnecting_github_releases_stopped_and_replaced_sandboxes() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert("tm-old".into(), ("sandbox-old".into(), Phase::Stopped));
    h.owner
        .store
        .update(THREAD, |record| {
            let mut old = record.clone();
            old.name = "tm-old".into();
            old.sandbox_id = Some("sandbox-old".into());
            old.replaced.clear();
            Record {
                replaced: vec![serde_json::to_value(old).unwrap()],
                ..record
            }
        })
        .unwrap();
    let mut env = desired("stop", "suspended");
    env["providerRevision"] = json!(2);
    env["appliedProviderRevision"] = json!(2);
    env["githubProviders"] = json!([]);
    h.owner.converge(&env).await.unwrap();
    settle_replaced_releases(&mut h).await;
    let calls = h.placement.calls();
    assert!(
        calls.iter().any(|call| call == "release tm-thread1 []"),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|call| call == "release tm-old []"),
        "{calls:?}"
    );
    h.placement.calls.lock().unwrap().clear();
    h.owner.converge(&env).await.unwrap();
    assert!(
        h.placement.calls().is_empty(),
        "unchanged providers stay put"
    );
    // A deleted retained allocation must not block the current one. A reused
    // name belongs to a different allocation and must not be modified either.
    for replacement in [None, Some(("different-id".into(), Phase::Stopped))] {
        h.placement.sandboxes.lock().unwrap().remove("tm-old");
        if let Some(replacement) = replacement {
            h.placement
                .sandboxes
                .lock()
                .unwrap()
                .insert("tm-old".into(), replacement);
        }
        h.placement.calls.lock().unwrap().clear();
        h.owner.released_stopped_providers.clear();
        h.owner.replaced_releases = Default::default();
        h.owner
            .store
            .update(THREAD, |mut record| {
                let old = record.replaced[0].as_object_mut().unwrap();
                old.remove("sandboxGoneAt");
                record
            })
            .unwrap();
        h.owner.converge(&env).await.unwrap();
        settle_replaced_releases(&mut h).await;
        assert_eq!(h.placement.calls(), vec!["release tm-thread1 []"]);
    }
    *h.placement.unreachable.lock().unwrap() = true;
    h.owner.released_stopped_providers.clear();
    h.owner.replaced_releases = Default::default();
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.replaced[0]["sandboxGoneAt"] = Value::Null;
            record
        })
        .unwrap();
    h.owner.converge(&env).await.unwrap();
    for _ in 0..40 {
        h.owner.advance_replaced_releases().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !h.owner.replaced_releases.idle(),
        "unknown presence remains retryable"
    );
}

/// Hosted, 1 Dec 2026: a team revoked an OpenRouter connection while its team workspace
/// was stopped. The stopped workspace kept it attached, OpenShell refused to delete an
/// attached provider, and the revoke stayed "revoking" for days. A stopped workspace now
/// detaches what it no longer wants, as a stopped thread does, and keeps what it does.
#[tokio::test]
async fn a_stopped_workspace_releases_a_revoked_provider() {
    const CHOSEN: &str = "system-provider-0123456789abcdef0123456789abcdef";
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    let key = state::workspace_key("project-1");
    let record = h.owner.store.get(THREAD).unwrap().clone();
    h.owner.store.put(&key, record).unwrap();
    let env = json!({"kind":"workspace","projectId":"project-1","organizationId":"org-1",
        "want":"stop","phase":"suspended","generation":3,"providerRevision":2,
        "modelProviders":[CHOSEN]});
    h.owner.converge(&env).await.unwrap();
    assert_eq!(
        h.placement.calls(),
        vec![format!("release {NAME} [{CHOSEN}]")]
    );
    h.placement.calls.lock().unwrap().clear();
    h.owner.converge(&env).await.unwrap();
    assert!(
        h.placement.calls().is_empty(),
        "unchanged providers stay put"
    );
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
    for (phase, observed) in [("lost", Phase::Stopped), ("suspended", Phase::Stopped)] {
        let (calls, activate) = next_generation(phase, Some(observed), Held::Record).await;
        assert_eq!(calls, [format!("start {NAME}")], "{phase}/{observed:?}");
        assert_eq!(activate["generation"], 4);
        assert_eq!(activate["sandboxId"], SANDBOX, "same sandbox and files");
    }
}

#[tokio::test]
async fn a_running_sandbox_is_rebooted_so_its_entry_boots_the_next_generation() {
    // A loss the agent itself survives (for example sandbox commands refused by the
    // gateway) leaves the sandbox Ready and its agent serving with the lost
    // generation's key. Starting it again would change nothing inside: the next
    // generation's boot would stay unconsumed and Studio's requests refused (401).
    for losses in [0, 1] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
        h.owner
            .counted_losses
            .insert(THREAD.to_owned(), (SANDBOX.into(), losses));
        let _ = h.owner.converge(&desired("run", "lost")).await;
        assert_eq!(
            h.placement.calls(),
            [format!("stop {NAME}"), format!("start {NAME}")],
            "after {losses} losses"
        );
        let activate = h
            .sent("activate")
            .await
            .first()
            .cloned()
            .unwrap_or_default();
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
    let mut h = Harness::thread(Some(Phase::Failed), vec![lifecycle("activate", 409)]).await;
    let _ = h.owner.converge(&desired("run", "lost")).await;
    assert_eq!(
        h.placement.calls(),
        [format!("stop {NAME}"), format!("start {NAME}")]
    );
    let activate = h
        .sent("activate")
        .await
        .first()
        .cloned()
        .unwrap_or_default();
    assert_eq!(activate["sandboxId"], SANDBOX);
    let journal = std::fs::read_to_string(h._root.path().join("owner-journal.jsonl")).unwrap();
    let restarted: Value = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["event"] == "restarted")
        .unwrap();
    assert_eq!(restarted["reboot"], true, "stopped, then started");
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
async fn a_sandbox_that_keeps_not_answering_is_rebooted_then_replaced() {
    // Ready but unanswered (for example guest SSH wedged): reboot until the
    // threshold, then replace.
    for (losses, expected) in [
        (2, vec![format!("stop {NAME}"), format!("start {NAME}")]),
        (
            3,
            vec![format!("delete {NAME}"), "create tm-thread1-4".to_owned()],
        ),
    ] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
        h.owner
            .counted_losses
            .insert(THREAD.to_owned(), (SANDBOX.into(), losses));
        let _ = h.owner.converge(&desired("run", "lost")).await;
        assert_eq!(h.placement.calls(), expected, "after {losses} losses");
    }
}

#[test]
fn in_place_recovery_escalates_with_consecutive_losses() {
    for running in [false, true] {
        let first = if running {
            InPlace::Reboot
        } else {
            InPlace::Start
        };
        assert_eq!(InPlace::after(0, running), first);
        assert_eq!(InPlace::after(1, running), first);
        assert_eq!(InPlace::after(2, running), InPlace::Reboot);
        assert_eq!(InPlace::after(3, running), InPlace::Replace);
        assert_eq!(InPlace::after(40, running), InPlace::Replace);
    }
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

async fn ambiguous_initial_create_reuses_request_after_restart(workspace: bool) {
    let h = Harness::holding(Held::Nothing, None, vec![]).await;
    let mut work = desired("run", "requested");
    work["generation"] = json!(0);
    if workspace {
        work["kind"] = json!("workspace");
        work["projectId"] = json!("project-1");
    }
    let key = if workspace {
        workspace_key("project-1")
    } else {
        THREAD.into()
    };
    let Harness {
        mut owner,
        placement,
        system,
        _identity,
        _root,
    } = h;
    *placement.expected_create_state.lock().unwrap() = Some(_root.path().join("owner-state.json"));
    *placement.ambiguous_create.lock().unwrap() = true;
    assert!(
        owner
            .converge(&work)
            .await
            .unwrap_err()
            .to_string()
            .contains("ambiguous create response")
    );
    let request = owner
        .store
        .get(&key)
        .unwrap()
        .creation_request_id()
        .unwrap()
        .to_owned();
    assert!(owner.store.get(&key).unwrap().sandbox_id.is_none());
    assert!(placement.sandboxes.lock().unwrap().is_empty());
    // Reopen the actual persisted store, so an in-memory UUID alone cannot pass.
    drop(owner);
    let mut owner = reopened(
        config(_root.path(), &system.uri(), &_identity.path),
        placement.clone(),
    );
    assert_eq!(
        owner
            .store
            .get(&key)
            .unwrap()
            .creation_request_id()
            .unwrap(),
        request
    );
    *placement.ambiguous_create.lock().unwrap() = false;
    let _ = owner.converge(&work).await;
    assert_eq!(
        *placement.create_requests.lock().unwrap(),
        [Some(request.clone()), Some(request)]
    );
    assert!(owner.store.get(&key).unwrap().sandbox_id.is_some());
}

#[tokio::test]
async fn ambiguous_thread_create_reuses_request_after_restart() {
    ambiguous_initial_create_reuses_request_after_restart(false).await;
}

#[tokio::test]
async fn ambiguous_workspace_create_reuses_request_after_restart() {
    ambiguous_initial_create_reuses_request_after_restart(true).await;
}

async fn legacy_pending_creation_requires_original_request(workspace: bool) {
    let mut h = Harness::holding(Held::Nothing, None, vec![]).await;
    let mut work = desired("run", "requested");
    work["generation"] = json!(0);
    if workspace {
        work["kind"] = json!("workspace");
        work["projectId"] = json!("project-1");
    }
    let key = if workspace {
        workspace_key("project-1")
    } else {
        THREAD.into()
    };
    *h.placement.ambiguous_create.lock().unwrap() = true;
    assert!(h.owner.converge(&work).await.is_err());
    let original = h
        .owner
        .store
        .get(&key)
        .unwrap()
        .creation_request_id()
        .unwrap()
        .to_owned();
    h.owner
        .store
        .update(&key, |mut record| {
            record.creation_request_id = None;
            record
        })
        .unwrap();
    h.placement.create_requests.lock().unwrap().clear();
    let before = h.owner.store.get(&key).unwrap().clone();
    let error = h.owner.converge(&work).await.unwrap_err();
    assert!(error.to_string().contains("creationRequestId missing"));
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
    assert_eq!(h.owner.store.get(&key).unwrap(), &before);
    // An operator can restore the exact original Access operation without resetting the record.
    h.owner
        .store
        .update(&key, |mut record| {
            record.creation_request_id = Some(original.clone());
            record
        })
        .unwrap();
    *h.placement.ambiguous_create.lock().unwrap() = false;
    let _ = h.owner.converge(&work).await;
    assert_eq!(
        *h.placement.create_requests.lock().unwrap(),
        [Some(original)]
    );
    assert!(h.owner.store.get(&key).unwrap().sandbox_id.is_some());
}

#[tokio::test]
async fn legacy_pending_thread_without_creation_request_requires_recovery() {
    legacy_pending_creation_requires_original_request(false).await;
}

#[tokio::test]
async fn legacy_pending_workspace_without_creation_request_requires_recovery() {
    legacy_pending_creation_requires_original_request(true).await;
}

#[tokio::test]
async fn a_refused_create_retries_with_a_fresh_request_under_its_name() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut first = desired("run", "requested");
    first["generation"] = json!(0);
    *h.placement.create_refused.lock().unwrap() = true;
    assert!(h.owner.converge(&first).await.is_err());
    *h.placement.create_refused.lock().unwrap() = false;
    let _ = h.owner.converge(&first).await;
    let requests = h.placement.create_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_ne!(
        requests[0], requests[1],
        "the refused request identity is not replayed"
    );
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.name, NAME, "the sandbox name is kept");
    assert_eq!(record.creation_request_id, requests[1]);
    assert_eq!(record.sandbox_id.as_deref(), Some("tm-thread1-id"));
}

/// A first launch whose sandbox failed readiness, then the paced retry.
async fn retried_failed_first_launch(restarts: bool) -> Harness {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut first = desired("run", "requested");
    first["generation"] = json!(0);
    *h.placement.create_fails.lock().unwrap() = true;
    assert!(h.owner.converge(&first).await.is_err());
    *h.placement.create_fails.lock().unwrap() = false;
    *h.placement.start_fails.lock().unwrap() = !restarts;
    let _ = h.owner.converge(&first).await;
    h
}

#[tokio::test]
async fn a_failed_first_launch_is_restarted_under_its_name() {
    let h = retried_failed_first_launch(true).await;
    assert_eq!(
        h.placement.calls(),
        [
            format!("create {NAME}"),
            format!("stop {NAME}"),
            format!("start {NAME}")
        ],
        "the leftover is reconciled, never created again"
    );
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.name, NAME);
    assert_eq!(record.sandbox_id.as_deref(), Some("tm-thread1-id"));
}

#[tokio::test]
async fn a_failed_first_launch_that_will_not_restart_is_replaced() {
    let h = retried_failed_first_launch(false).await;
    assert_eq!(
        h.placement.calls(),
        [
            format!("create {NAME}"),
            format!("stop {NAME}"),
            format!("start {NAME}"),
            format!("delete {NAME}"),
            "create tm-thread1-1".into()
        ]
    );
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.sandbox_id.as_deref(), Some("tm-thread1-1-id"));
    assert_eq!(
        record.replaced.len(),
        1,
        "the failed launch is kept as replaced"
    );
}

#[tokio::test]
async fn a_stuck_sandbox_whose_deletion_is_refused_is_still_replaced() {
    let mut h = Harness::holding(Held::Nothing, None, vec![lifecycle("activate", 409)]).await;
    let mut first = desired("run", "requested");
    first["generation"] = json!(0);
    *h.placement.create_fails.lock().unwrap() = true;
    assert!(h.owner.converge(&first).await.is_err());
    *h.placement.create_fails.lock().unwrap() = false;
    *h.placement.start_fails.lock().unwrap() = true;
    *h.placement.delete_fails.lock().unwrap() = true;
    let _ = h.owner.converge(&first).await;
    assert_eq!(
        h.placement.calls(),
        [
            format!("create {NAME}"),
            format!("stop {NAME}"),
            format!("start {NAME}"),
            format!("delete {NAME}"),
            "create tm-thread1-1".into()
        ],
        "a refused delete does not stop the replacement"
    );
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.sandbox_id.as_deref(), Some("tm-thread1-1-id"));
    assert_eq!(record.replaced.len(), 1, "the leftover is kept for cleanup");
}

// Planned stops.

#[tokio::test]
async fn a_thread_asked_to_stop_is_asked_once_to_end_its_turn() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let asked = desired("run", "suspend_requested");
    let _ = h.owner.converge(&asked).await;
    let _ = h.owner.converge(&asked).await;
    let wind_downs = |h: &Harness| {
        h.placement
            .calls()
            .into_iter()
            .filter(|call| call.starts_with("wind down"))
            .collect::<Vec<_>>()
    };
    assert_eq!(wind_downs(&h), [format!("wind down {NAME} 3")]);
    // A serving thread nobody asked to stop is left alone.
    let mut serving = Harness::thread(Some(Phase::Ready), vec![]).await;
    let _ = serving.owner.converge(&desired("run", "active")).await;
    assert!(wind_downs(&serving).is_empty());
}

#[tokio::test]
async fn a_quiesced_thread_is_stopped_after_acknowledging() {
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![lifecycle("acknowledge", 200), lifecycle("stopped", 200)],
    )
    .await;
    let record = h.owner.store.get(THREAD).unwrap().clone();
    h.owner
        .converge(&desired("stop", "quiesced"))
        .await
        .unwrap();
    assert_eq!(h.sent("acknowledge").await.len(), 1);
    assert_eq!(h.placement.calls(), [format!("stop {NAME}")]);
    let receipts = h.sent("stopped").await;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["sandboxId"], SANDBOX);
    assert_eq!(receipts[0]["generation"], 3);
    assert_eq!(h.owner.store.get(THREAD).unwrap(), &record);
    assert_eq!(
        h.placement.sandboxes.lock().unwrap()[NAME],
        (SANDBOX.to_owned(), Phase::Stopped)
    );
}

#[tokio::test]
async fn an_unconfirmed_stop_withholds_receipt_and_retries_while_suspending() {
    for (id, phase) in [
        ("replacement-sandbox", Phase::Stopped),
        ("replacement-sandbox", Phase::Ready),
        (SANDBOX, Phase::Ready),
    ] {
        let mut h = Harness::thread(
            Some(Phase::Ready),
            vec![lifecycle("acknowledge", 200), lifecycle("stopped", 200)],
        )
        .await;
        let record = h.owner.store.get(THREAD).unwrap().clone();
        *h.placement.stop_observation.lock().unwrap() = Some((id.to_owned(), phase));
        let error = h
            .owner
            .converge(&desired("stop", "quiesced"))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("thread sandbox stop is not confirmed")
        );
        assert_eq!(h.sent("acknowledge").await.len(), 1);
        assert!(h.sent("stopped").await.is_empty());
        assert_eq!(h.placement.calls(), [format!("stop {NAME}")]);
        assert_eq!(h.owner.store.get(THREAD).unwrap(), &record);

        h.owner
            .converge(&desired("stop", "suspending"))
            .await
            .unwrap();
        assert_eq!(h.sent("acknowledge").await.len(), 1);
        let receipts = h.sent("stopped").await;
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["sandboxId"], SANDBOX);
        assert_eq!(receipts[0]["generation"], 3);
        assert_eq!(
            h.placement.calls(),
            [format!("stop {NAME}"), format!("stop {NAME}")]
        );
        assert_eq!(h.owner.store.get(THREAD).unwrap(), &record);
    }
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

const SOURCE: &str = "system-provider-0123456789abcdef0123456789abcdef";

async fn settle_replaced_releases(h: &mut Harness) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.owner.replaced_releases.idle() {
            h.owner.advance_replaced_releases().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("replaced sandboxes are released");
}

async fn finish_provider_refresh(h: &mut Harness, env: &Value) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(2), async {
        while h
            .owner
            .provider_updates
            .values()
            .any(|pending| !pending.task.is_finished())
        {
            tokio::task::yield_now().await;
        }
        h.owner.converge(env).await
    })
    .await?
}

#[tokio::test]
async fn a_blocked_provider_refresh_does_not_delay_a_chief_workspace_start() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.placement.provider_sync_gate.lock().unwrap() = Some(gate.clone());
    let active = desired("run", "active");
    h.owner
        .begin_provider_refresh(&active, THREAD, providers::revision(&active), "3".into())
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while h.placement.calls().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let key = workspace_key("project-1");
    h.owner
        .store
        .put(
            &key,
            Record {
                kind: Some("workspace".into()),
                name: "tw-project1".into(),
                sandbox_id: Some("chief-sandbox".into()),
                generation: Some(3),
                authority: Some(Authority::default()),
                ..Record::default()
            },
        )
        .unwrap();
    h.placement.sandboxes.lock().unwrap().insert(
        "tw-project1".into(),
        ("chief-sandbox".into(), Phase::Stopped),
    );
    let mut workspace = desired("run", "suspended");
    workspace["kind"] = json!("workspace");
    workspace["projectId"] = json!("project-1");
    workspace["sandboxId"] = json!("chief-sandbox");
    tokio::time::timeout(Duration::from_secs(1), async {
        h.owner.converge(&active).await.unwrap();
        h.owner.converge(&workspace).await.unwrap();
        while !h.placement.calls().contains(&"start tw-project1".into()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a provider refresh must not block Chief startup");
    assert!(!h.owner.provider_updates[THREAD].task.is_finished());
    // Another refresh or a stop of that same sandbox cannot overlap the mutation.
    h.owner.converge(&active).await.unwrap();
    let stopping = desired("stop", "quiesced");
    h.owner.converge(&stopping).await.unwrap();
    assert!(!h.placement.calls().contains(&format!("stop {NAME}")));
    gate.notify_one();
}

#[tokio::test]
async fn a_finished_provider_refresh_does_not_verify_a_new_revision_or_generation() {
    for change_generation in [false, true] {
        let mut h = Harness::thread(
            Some(Phase::Ready),
            vec![lifecycle("providers_refreshed", 200)],
        )
        .await;
        let mut work = desired("run", "active");
        work["providerRevision"] = json!(4);
        let gate = Arc::new(tokio::sync::Notify::new());
        *h.placement.provider_sync_gate.lock().unwrap() = Some(gate.clone());
        h.owner
            .begin_provider_refresh(&work, THREAD, providers::revision(&work), "4".into())
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while h.placement.calls().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if change_generation {
            work["generation"] = json!(5);
        } else {
            work["providerRevision"] = json!(5);
        }
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !h.owner.provider_updates[THREAD].task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(
            !h.owner
                .settle_provider_refresh(&work, THREAD)
                .await
                .unwrap()
        );
        assert!(!h.owner.checked_provider_bindings.contains_key(THREAD));
        assert!(h.owner.provider_updates.is_empty());
    }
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
            .and(path("/eve/v1/health"))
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
        // A thread keeps its source providers (here an Our Git connection) on refresh.
        env["githubProviders"] = json!([SOURCE]);

        h.owner.converge(&env).await.unwrap();
        assert!(
            h.placement.calls().is_empty(),
            "a generation no check has seen serving waits for its check"
        );
        h.owner.next_check.clear();
        *h.placement.provider_sync_fails.lock().unwrap() = true;
        h.owner.converge(&env).await.unwrap();
        assert!(finish_provider_refresh(&mut h, &env).await.is_err());
        assert!(h.sent(action).await.is_empty(), "failed sync must not ack");
        h.owner.next_check.clear();
        *h.placement.provider_sync_fails.lock().unwrap() = false;
        // A failed refresh waits before it spends access calls again.
        h.owner.converge(&env).await.unwrap();
        assert_eq!(h.placement.calls().len(), 1, "the retry is paced");
        assert!(h.sent(action).await.is_empty());
        h.owner.next_check.clear();
        h.owner.provider_refreshes.elapse(&key);
        h.owner.converge(&env).await.unwrap();
        finish_provider_refresh(&mut h, &env).await.unwrap();
        let receipts = h.sent(action).await;
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["generation"], 3);
        assert_eq!(receipts[0]["providerRevision"], 4);
        assert_eq!(
            receipts[0][if workspace { "projectId" } else { "threadId" }],
            json!(if workspace { "project-1" } else { THREAD })
        );
        let expected = if workspace {
            format!("providers {NAME} system-provider-new")
        } else {
            format!("providers {NAME} system-provider-new,{SOURCE}")
        };
        assert_eq!(h.placement.calls(), [expected.clone(), expected]);
        env["appliedProviderRevision"] = json!(4);
        h.owner.converge(&env).await.unwrap();
        assert_eq!(
            h.placement.calls().len(),
            2,
            "acknowledged revision is idle"
        );
        assert_eq!(h.sent(action).await.len(), 1);
        // A new owner must repair references even when the prior process
        // acknowledged attachment before the supervisor installed it.
        h.owner.checked_provider_bindings.clear();
        h.owner.next_check.clear();
        h.owner.converge(&env).await.unwrap();
        finish_provider_refresh(&mut h, &env).await.unwrap();
        assert_eq!(h.placement.calls().len(), 3);
        h.owner.converge(&env).await.unwrap();
        assert_eq!(
            h.placement.calls().len(),
            3,
            "verified generation stays idle"
        );
    }
}

#[tokio::test]
async fn a_refresh_publishes_the_hosted_coding_flag_and_an_older_agent_refusing_it_fails_nothing() {
    for refused in [false, true] {
        let mut h = Harness::thread(
            Some(Phase::Ready),
            vec![lifecycle("providers_refreshed", 200)],
        )
        .await;
        *h.placement.hosted_coding_refused.lock().unwrap() = refused;
        h.owner
            .next_check
            .insert(THREAD.into(), Instant::now() + CHECK_INTERVAL);
        h.owner.served.insert(THREAD.into(), 3);
        let mut env = desired("run", "active");
        env["providerRevision"] = json!(4);
        env["appliedProviderRevision"] = json!(3);
        env["hostedCoding"] = json!(true);
        h.owner.converge(&env).await.unwrap();
        finish_provider_refresh(&mut h, &env).await.unwrap();
        assert!(
            h.placement
                .calls()
                .contains(&format!("hosted coding {NAME} true")),
            "{:?}",
            h.placement.calls()
        );
        assert_eq!(
            h.sent("providers_refreshed").await.len(),
            1,
            "refused: {refused}"
        );
    }
}

#[tokio::test]
async fn an_unapplied_provider_revision_is_refreshed_before_the_next_check() {
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![lifecycle("providers_refreshed", 200)],
    )
    .await;
    // The last check found generation 3 serving; the next is a full interval away.
    h.owner
        .next_check
        .insert(THREAD.into(), Instant::now() + CHECK_INTERVAL);
    h.owner.served.insert(THREAD.into(), 3);
    let mut env = desired("run", "active");
    env["providerRevision"] = json!(4);
    env["appliedProviderRevision"] = json!(3);
    env["githubProviders"] = json!([SOURCE]);

    h.owner.converge(&env).await.unwrap();
    finish_provider_refresh(&mut h, &env).await.unwrap();
    let receipts = h.sent("providers_refreshed").await;
    assert_eq!(receipts.len(), 1, "repository access is attached at once");
    assert_eq!(receipts[0]["providerRevision"], 4);
    assert_eq!(h.placement.calls().len(), 1);

    // Desired state read before the receipt landed still says unapplied.
    h.owner.converge(&env).await.unwrap();
    assert_eq!(
        h.placement.calls().len(),
        1,
        "a refresh this owner finished is not repeated"
    );

    // A later revision, such as a second checkout, is refreshed at once too.
    env["providerRevision"] = json!(5);
    env["appliedProviderRevision"] = json!(4);
    h.owner.converge(&env).await.unwrap();
    finish_provider_refresh(&mut h, &env).await.unwrap();
    assert_eq!(h.placement.calls().len(), 2);
    assert_eq!(h.sent("providers_refreshed").await.len(), 2);

    // A newer generation has not served yet: it waits for its own check.
    env["generation"] = json!(4);
    env["providerRevision"] = json!(6);
    env["appliedProviderRevision"] = json!(5);
    h.owner.converge(&env).await.unwrap();
    assert_eq!(h.placement.calls().len(), 2);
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

#[tokio::test]
async fn a_running_workspace_reboots_in_place_under_any_grant() {
    // Under the previous grant or the current one, the running agent still holds
    // the lost generation's key; only a stop lets the entry consume the next boot.
    for previous_grant in [true, false] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let key = workspace_key("project-1");
        std::fs::write(
            h.owner.config.root.join("execution.json"),
            b"{\"current\":true}",
        )
        .unwrap();
        let mut old = h.owner.store.get(THREAD).unwrap().clone();
        old.kind = Some("workspace".into());
        old.name = "tw-project1".into();
        old.execution_sha256 = Some(if previous_grant {
            "booted-under-the-previous-grant".into()
        } else {
            boot::Grant::read(&h.owner.config.root).unwrap().sha256
        });
        let prior = h.placement.sandboxes.lock().unwrap().remove(NAME).unwrap();
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(old.name.clone(), prior);
        h.owner.store.remove(THREAD).unwrap();
        h.owner.store.put(&key, old).unwrap();
        // Stop before activation; this test owns no real runtime or provider.
        let work = json!({"projectId":"project-1", "organizationId":"org-1", "generation":3});
        provision_workspace_complete(&mut h, &work).await.unwrap();
        assert!(complete_workspace_steps(&mut h, &work).await.is_err());
        assert_eq!(
            h.placement.calls(),
            ["stop tw-project1", "start tw-project1"],
            "previous grant: {previous_grant}"
        );
    }
}

/// The harness's sandbox as a team workspace on the normal (Standard) runtime,
/// whose capability poll runs a command in the sandbox on every check.
fn standard_workspace(h: &mut Harness) -> String {
    let key = workspace_key("project-1");
    let mut record = h.owner.store.get(THREAD).unwrap().clone();
    record.kind = Some("workspace".into());
    record.name = "tw-project1".into();
    record.authority.as_mut().unwrap().runtime = crate::openshell::runtime::Runtime::Standard;
    record.workspace_image_revision = Some("image-1".into());
    let prior = h.placement.sandboxes.lock().unwrap().remove(NAME);
    if let Some(prior) = prior {
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(record.name.clone(), prior);
    }
    h.owner.store.remove(THREAD).unwrap();
    h.owner.store.put(&key, record).unwrap();
    *h.placement.exec_unauthenticated.lock().unwrap() = true;
    key
}

fn active_workspace() -> Value {
    json!({"kind":"workspace","projectId":"project-1","want":"run","phase":"active",
        "generation":3,"sandboxId":SANDBOX,"organizationId":"org-1"})
}

#[tokio::test]
async fn an_idle_workspace_attaches_its_clock_after_owner_restart_and_upgrades_in_place() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let key = serving_workspace(&mut h);
    h.owner
        .store
        .update(&key, |record| Record {
            binding_id: Some(uuid::Uuid::new_v4().to_string()),
            agent_digest: Some("a".repeat(64)),
            ..record
        })
        .unwrap();
    // Reload the durable record with empty owner-local relay/activity maps.
    drop(h.owner);
    h.owner = reopened(
        config(h._root.path(), &h.system.uri(), &h._identity.path),
        h.placement.clone(),
    );
    h.owner.config.sandbox_agent =
        Some(super::agent_bundle::SandboxAgent::fixture(&"b".repeat(64)));
    assert_eq!(h.owner.quiet(&key), None);
    let mut env = active_workspace();
    h.owner.converge(&env).await.unwrap();
    assert!(h.owner.relays.contains_key(&key));
    assert!(h.owner.quiet(&key).is_some_and(|seconds| seconds < 300));
    assert!(h.sent("workspace_lost").await.is_empty());
    // No ask or callback was needed to start the clock.
    h.owner.activity[&key].idle_for(300);
    h.owner.converge(&env).await.unwrap();
    assert_eq!(h.sent("workspace_lost").await.len(), 1);
    env["phase"] = json!("lost");
    provision_workspace_complete(&mut h, &env).await.unwrap();
    assert!(
        complete_workspace_steps(&mut h, &env).await.is_err(),
        "fixture stops at activation"
    );
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1", "start tw-project1"]
    );
    assert_eq!(
        h.owner.store.get(&key).unwrap().sandbox_id.as_deref(),
        Some(SANDBOX)
    );
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_workspace_auth_loop_keeps_its_backoff_park_and_operator_status() {
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![
            lifecycle("workspace_lost", 200),
            lifecycle("workspace_start_status", 200),
        ],
    )
    .await;
    let key = standard_workspace(&mut h);
    let env = active_workspace();
    for loss in 1..=backoff::MAX_LOSSES {
        h.owner.backoff.elapse("project-1");
        h.owner.exec_failing_since.insert(
            key.clone(),
            Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
        );
        h.owner.next_check.remove(&key);
        let result = h.owner.converge(&env).await;
        // Include the poll's settlement: the previous regression stopped at lose,
        // missing that this successful return erased its delay and park.
        h.owner
            .settle_converged(
                "project-1",
                &env,
                (&env["phase"], &env["generation"]),
                result,
            )
            .await;
        assert_eq!(h.owner.losses(&key), loss);
        if loss < backoff::MAX_LOSSES {
            assert!(
                !h.owner.backoff.ready("project-1", Instant::now()),
                "loss {loss} must pace recovery"
            );
            assert!(!h.owner.backoff.parked("project-1", "\"run\":\"lost\":3"));
        }
    }
    assert!(h.owner.backoff.parked("project-1", "\"run\":\"lost\":3"));
    // A readiness failure settled after the same loss must not advertise a retry.
    assert_eq!(
        h.owner.settled(
            "project-1",
            &json!("run"),
            &json!("starting"),
            &json!(3),
            Err(anyhow::anyhow!("agent did not answer"))
        ),
        Some(("startup_failed", None))
    );
    assert!(h.owner.backoff.parked("project-1", "\"run\":\"lost\":3"));
    let last = h.sent("workspace_lost").await.pop().unwrap();
    assert!(
        last["reason"].as_str().unwrap().starts_with(
            "restarts stopped after 8 failed tries; last cause: sandbox commands failed"
        )
    );
    let mut lost = env.clone();
    lost["phase"] = json!("lost");
    h.owner.publish_workspace_start_status(&lost).await;
    let status = h.sent("workspace_start_status").await.pop().unwrap();
    assert_eq!(status["status"], "failed");
    assert_eq!(status["failureClass"], "startup_failed");
    assert!(status["nextAttemptAt"].is_null());
    let journal = std::fs::read_to_string(h._root.path().join("owner-journal.jsonl")).unwrap();
    assert!(
        journal
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|event| event["event"] == "loss_backoff" && event["parked"] == true)
    );
    h.system
        .register(
            Mock::given(method("POST"))
                .and(path(LIFECYCLE))
                .and(body_partial_json(json!({"action":"desired"})))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"environments":[lost]})),
                ),
        )
        .await;
    h.owner.config.interval_ms = 1;
    let observed_polls = async {
        loop {
            let count = h
                .system
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
                .filter(|body| body["action"] == "desired")
                .count();
            if count >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        result = h.owner.converge_forever() => panic!("owner stopped: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(5), observed_polls) => result.unwrap(),
    }
    assert!(h.owner.backoff.parked("project-1", "\"run\":\"lost\":3"));
    assert!(
        h.placement.calls().is_empty(),
        "polling during a park makes no stop/start calls"
    );
    assert!(!h.owner.backoff.lapse(
        "project-1",
        Instant::now(),
        super::workspace::ready_watch::PARK_LAPSE
    ));
    assert!(h.owner.backoff.lapse(
        "project-1",
        Instant::now() + super::workspace::ready_watch::PARK_LAPSE,
        super::workspace::ready_watch::PARK_LAPSE
    ));
}

#[tokio::test]
async fn a_running_workspace_moves_to_the_installed_agent_only_once_quiet() {
    const QUIET: &str = "installed agent changed while the workspace was quiet";
    let installed = "b".repeat(64);
    let day = 24 * 60 * 60;
    // (booted agent, quiet seconds, seconds already behind, the reason it ends for)
    for (booted, quiet, behind, ends) in [
        ("a".repeat(64), Some(240), None, None),
        ("a".repeat(64), None, None, None),
        (installed.clone(), Some(3600), None, None),
        ("a".repeat(64), Some(300), None, Some(QUIET)),
        // An agent update never interrupts work, even after a day behind.
        ("a".repeat(64), Some(0), Some(day - 60), None),
        ("a".repeat(64), Some(0), Some(day), None),
        ("a".repeat(64), Some(300), Some(day), Some(QUIET)),
        // A mark left from an earlier agent does not end a generation on the installed one.
        (installed.clone(), Some(0), Some(day), None),
    ] {
        let mut h =
            Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
        h.owner.config.sandbox_agent = Some(super::agent_bundle::SandboxAgent::fixture(&installed));
        let key = serving_workspace(&mut h);
        let now = super::workspace::image::now();
        h.owner
            .store
            .update(&key, |record| Record {
                agent_digest: Some(booted.clone()),
                agent_behind_since: behind.map(|behind| now - behind),
                ..record
            })
            .unwrap();
        let mut env = active_workspace();
        env["quietSeconds"] = json!(quiet);
        let activity = super::agent_activity::Activity::new();
        let call = if let Some(seconds) = quiet {
            activity.idle_for(seconds as u64);
            None
        } else {
            Some(activity.call())
        };
        h.owner.activity.insert(key.clone(), activity);
        h.owner.converge(&env).await.unwrap();
        drop(call);
        let lost = h.sent("workspace_lost").await;
        let case = format!("{booted:.4} quiet {quiet:?} behind {behind:?}");
        assert_eq!(lost.len(), usize::from(ends.is_some()), "{case}");
        if let Some(reason) = ends {
            assert_eq!(lost[0]["reason"], reason, "{case}");
        }
        // The clock starts when the owner first sees the generation behind, and only then.
        let since = h.owner.store.get(&key).unwrap().agent_behind_since;
        assert_eq!(since.is_some(), booted != installed, "{case}");
    }
}

fn execution_grant(runtime_url: &str, revision: &str) -> String {
    execution_grant_of("t", runtime_url, revision)
}

#[tokio::test]
async fn an_agent_update_preserves_an_in_flight_ask_then_upgrades_the_same_workspace() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let key = serving_workspace(&mut h);
    h.owner.config.sandbox_agent =
        Some(super::agent_bundle::SandboxAgent::fixture(&"b".repeat(64)));
    h.owner
        .store
        .update(&key, |record| Record {
            agent_digest: Some("a".repeat(64)),
            agent_behind_since: Some(super::workspace::image::now() - 2 * 24 * 60 * 60),
            ..record
        })
        .unwrap();
    let activity = super::agent_activity::Activity::new();
    let call = activity.call();
    h.owner.activity.insert(key.clone(), activity.clone());
    let (finish, wait) = tokio::sync::oneshot::channel();
    let (completed, answer) = tokio::sync::oneshot::channel();
    // A held relay call, as during a long Chief model step. Losing the workspace
    // aborts this task and drops its answer, just as it does the actual relay.
    h.owner.relays.insert(
        key.clone(),
        tokio::spawn(async move {
            let _call = call;
            wait.await.unwrap();
            completed.send("Answer").unwrap();
        }),
    );
    let mut env = active_workspace();
    env["quietSeconds"] = json!(3600);
    h.owner.converge(&env).await.unwrap();
    assert!(h.sent("workspace_lost").await.is_empty());
    assert_eq!(h.owner.store.get(&key).unwrap().generation, Some(3));
    assert!(h.placement.calls().is_empty());
    finish.send(()).unwrap();
    assert_eq!(
        answer.await.unwrap(),
        "Answer",
        "the original ask completes"
    );
    h.owner.relays.remove(&key).unwrap().await.unwrap();

    // A stale Studio clock cannot skip the quiet interval after the call ends.
    h.owner.converge(&env).await.unwrap();
    assert!(h.sent("workspace_lost").await.is_empty());
    activity.idle_for(300);
    h.owner.converge(&env).await.unwrap();
    assert_eq!(h.sent("workspace_lost").await.len(), 1);
    // Earlier agent failures must not turn this planned update into replacement.
    h.owner
        .counted_losses
        .insert(key.clone(), (SANDBOX.into(), 3));
    env["phase"] = json!("lost");
    provision_workspace_complete(&mut h, &env).await.unwrap();
    assert!(
        complete_workspace_steps(&mut h, &env).await.is_err(),
        "fixture stops at activation"
    );
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1", "start tw-project1"]
    );
    assert_eq!(
        h.owner.store.get(&key).unwrap().sandbox_id.as_deref(),
        Some(SANDBOX)
    );
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
}

fn execution_grant_of(tenant: &str, runtime_url: &str, revision: &str) -> String {
    json!({"org-1": {"tenantId": tenant, "projectId": "p", "runtimeUrl": runtime_url,
        "applicationId": "system-agent", "revision": revision}})
    .to_string()
}

/// The harness's sandbox as team workspace `project-1`, serving generation 3.
fn serving_workspace(h: &mut Harness) -> String {
    let key = workspace_key("project-1");
    let mut record = h.owner.store.get(THREAD).unwrap().clone();
    record.kind = Some("workspace".into());
    record.name = "tw-project1".into();
    record.generation = Some(3);
    let prior = h.placement.sandboxes.lock().unwrap().remove(NAME).unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert(record.name.clone(), prior);
    h.owner.store.remove(THREAD).unwrap();
    h.owner.store.put(&key, record).unwrap();
    key
}

#[tokio::test]
async fn a_release_that_changes_only_the_revision_keeps_a_serving_workspace() {
    const URL: &str = "http://127.0.0.1:1/";
    // A Standalone install moves the host Agent to another port with its revision.
    const MOVED: &str = "http://127.0.0.1:2/";
    for (signed, released, loses) in [
        (json!("source:a"), execution_grant(URL, "source:b"), false),
        (json!("source:a"), execution_grant(MOVED, "source:b"), false),
        // System signs new conversations for the released revision: an owner or a
        // System from before the report, or a generation another owner booted.
        (Value::Null, execution_grant(URL, "source:b"), true),
        (json!("source:b"), execution_grant(URL, "source:b"), true),
        (
            json!("source:a"),
            execution_grant_of("other", URL, "source:a"),
            true,
        ),
    ] {
        let mut h =
            Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
        let grant = h.owner.config.root.join("execution.json");
        std::fs::write(&grant, execution_grant(URL, "source:a")).unwrap();
        let booted = boot::Grant::read(&h.owner.config.root).unwrap();
        let key = serving_workspace(&mut h);
        h.owner
            .store
            .update(&key, |record| Record {
                execution_sha256: Some(booted.sha256.clone()),
                execution_scope_sha256: Some(booted.scope_sha256.clone()),
                execution_revision: booted.revision.clone(),
                ..record
            })
            .unwrap();
        std::fs::write(&grant, &released).unwrap();
        let mut env = active_workspace();
        env["applicationRevision"] = signed.clone();
        h.owner.converge(&env).await.unwrap();
        let lost = h.sent("workspace_lost").await;
        assert_eq!(lost.len(), usize::from(loses), "{signed} {released}");
        if loses {
            assert_eq!(lost[0]["reason"], "organization execution grant changed");
        }
    }
}

#[tokio::test]
async fn a_workspace_generation_reports_and_records_the_revision_it_boots_with() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    std::fs::write(
        h.owner.config.root.join("execution.json"),
        execution_grant("http://127.0.0.1:1/", "source:a"),
    )
    .unwrap();
    let booted = boot::Grant::read(&h.owner.config.root).unwrap();
    let key = serving_workspace(&mut h);
    // A record an older owner kept from an earlier generation.
    h.owner
        .store
        .update(&key, |record| Record {
            execution_scope_sha256: Some("earlier".into()),
            execution_revision: Some("source:earlier".into()),
            ..record
        })
        .unwrap();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"workspace_activate"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "bindingId":"00000000-0000-4000-8000-000000000003",
            "key":concat!("test-generation-", "key-with-at-least-32-bytes"),
            "systemPrincipal":{"issuer":"https://issuer.example","subject":"system"},
            "agentPrincipal":{"issuer":"https://issuer.example","subject":"agent"}
        })))
        .mount(&h.system)
        .await;
    // This harness answers no readiness probe; the boot itself completes.
    let _ = h.owner.boot_workspace("project-1", SANDBOX, 4).await;
    let activation = h.sent("workspace_activate").await;
    assert_eq!(activation[0]["applicationRevision"], "source:a");
    let record = h.owner.store.get(&key).unwrap();
    assert_eq!(record.execution_sha256, Some(booted.sha256));
    assert_eq!(record.execution_scope_sha256, Some(booted.scope_sha256));
    assert_eq!(record.execution_revision, booted.revision);
}

#[tokio::test]
async fn a_grant_that_changes_during_the_boot_is_not_the_revision_the_generation_keeps() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let grant = h.owner.config.root.join("execution.json");
    std::fs::write(&grant, execution_grant("http://127.0.0.1:1/", "source:a")).unwrap();
    let key = serving_workspace(&mut h);
    // The installer writes the next grant after the owner reported `source:a` and
    // before the boot reads the grant for the sandbox.
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"workspace_activate"})))
        .respond_with(move |_: &wiremock::Request| {
            std::fs::write(&grant, execution_grant("http://127.0.0.1:1/", "source:b")).unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "bindingId":"00000000-0000-4000-8000-000000000003",
                "key":concat!("test-generation-", "key-with-at-least-32-bytes"),
                "systemPrincipal":{"issuer":"https://issuer.example","subject":"system"},
                "agentPrincipal":{"issuer":"https://issuer.example","subject":"agent"}
            }))
        })
        .mount(&h.system)
        .await;
    let _ = h.owner.boot_workspace("project-1", SANDBOX, 4).await;
    assert_eq!(
        h.sent("workspace_activate").await[0]["applicationRevision"],
        "source:a"
    );
    let record = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(record.execution_revision, None);
    // So System signing `source:a` does not keep this generation at the next change.
    assert!(h.owner.booted_under_other_grant(&record, Some("source:a")));
}

#[tokio::test]
async fn a_gone_or_failed_workspace_is_reported_lost_although_its_commands_fail() {
    for (phase, reason) in [
        (None, "provider confirmed the sandbox is missing"),
        (
            Some(Phase::Failed),
            "sandbox stayed Failed beyond the startup window",
        ),
    ] {
        let mut h = Harness::thread(phase, vec![lifecycle("workspace_lost", 200)]).await;
        let key = standard_workspace(&mut h);
        h.owner.starting_since.insert(
            key.clone(),
            Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
        );
        h.owner.converge(&active_workspace()).await.unwrap();
        let lost = h.sent("workspace_lost").await;
        assert_eq!(lost.len(), 1, "{phase:?}");
        assert_eq!(lost[0]["reason"], reason);
    }
}

#[tokio::test]
async fn a_workspace_whose_commands_stay_unauthenticated_recovers_in_place() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let key = standard_workspace(&mut h);
    h.owner.converge(&active_workspace()).await.unwrap();
    assert!(
        h.sent("workspace_lost").await.is_empty(),
        "one refused command is retried"
    );
    h.owner.exec_failing_since.insert(
        key.clone(),
        Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
    );
    h.owner.next_check.remove(&key);
    h.owner.converge(&active_workspace()).await.unwrap();
    let lost = h.sent("workspace_lost").await;
    assert_eq!(lost.len(), 1);
    assert!(
        lost[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("sandbox commands failed beyond the startup window"),
        "{}",
        lost[0]["reason"]
    );
    // Agent failures do not prove that a provider-ready durable sandbox is lost.
    h.owner
        .counted_losses
        .insert(key.clone(), (SANDBOX.into(), 3));
    let work = json!({"projectId":"project-1", "organizationId":"org-1", "generation":3});
    provision_workspace_complete(&mut h, &work).await.unwrap();
    assert!(
        complete_workspace_steps(&mut h, &work).await.is_err(),
        "stops at activation"
    );
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1", "start tw-project1"]
    );
    let record = h.owner.store.get(&key).unwrap();
    assert_eq!(record.name, "tw-project1");
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    assert!(record.replaced.is_empty());
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn changed_workspace_image_creates_successor_and_retains_old_storage() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = workspace_key("project-1");
    let mut old = h.owner.store.get(THREAD).unwrap().clone();
    old.kind = Some("workspace".into());
    old.name = "tw-project1".into();
    let prior = h.placement.sandboxes.lock().unwrap().remove(NAME).unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert(old.name.clone(), prior);
    old.workspace_image_revision = Some("contract-1/workspace-0".into());
    h.owner.store.remove(THREAD).unwrap();
    h.owner.store.put(&key, old).unwrap();
    let revision = "contract-1/workspace-1".to_owned();
    h.owner.config.workspace_image_revision = Some(revision.clone());
    h.owner.config.retain_replaced_workspaces = true;
    // Stop before activation; this test owns no real runtime or provider.
    assert!(
        provision_workspace_complete(
            &mut h,
            &json!({"kind":"workspace","projectId":"project-1",
        "organizationId":"org-1","generation":3})
        )
        .await
        .is_err()
    );
    assert!(
        h.placement
            .calls()
            .iter()
            .any(|call| call == "transfer tw-project1 tw-project1-4")
    );
    assert!(
        h.placement
            .calls()
            .iter()
            .any(|call| call == "restore definitions tw-project1-4")
    );
    let record = h.owner.store.get(&key).unwrap();
    assert_eq!(record.workspace_image_revision, Some(revision));
    assert_eq!(record.replaced.len(), 1);
    h.owner.delete_replaced(&key).await;
    assert!(
        h.placement
            .calls()
            .iter()
            .any(|call| call == "stop tw-project1")
    );
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tw-project1")
    );
}

#[tokio::test]
async fn workspace_image_transfer_retries_before_committing_for_both_runtimes() {
    use crate::openshell::runtime::Runtime;
    for runtime in [Runtime::Standard, Runtime::Docker] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        *h.placement.docker_cli_missing.lock().unwrap() = true;
        let key = standard_workspace(&mut h);
        h.owner
            .store
            .update(&key, |record| Record {
                authority: Some(Authority {
                    runtime,
                    ..record.authority.unwrap()
                }),
                ..record
            })
            .unwrap();
        h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
        h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
        h.owner.config.workspace_image_revision = Some("image-2".into());
        *h.placement.restore_definitions_fails.lock().unwrap() = true;
        let work = json!({"kind":"workspace","projectId":"project-1",
            "organizationId":"org-1","generation":3});
        assert!(provision_workspace_complete(&mut h, &work).await.is_err());
        let first = h.owner.store.get(&key).unwrap().clone();
        assert_eq!(first.name, "tw-project1");
        assert_eq!(first.sandbox_id.as_deref(), Some(SANDBOX));
        assert!(h.sent("workspace_activate").await.is_empty());
        assert!(
            h.placement
                .calls()
                .ends_with(&["start tw-project1".into(), "thaw tw-project1".into()])
        );
        // A retry discards the saved uncommitted allocation before copying again.
        let encoded = serde_json::to_vec(&first).unwrap();
        h.owner
            .store
            .put(&key, serde_json::from_slice(&encoded).unwrap())
            .unwrap();
        *h.placement.restore_definitions_fails.lock().unwrap() = false;
        // Deletion advances the journal before the next pass copies and activates.
        assert!(provision_workspace_complete(&mut h, &work).await.is_ok());
        assert!(provision_workspace_complete(&mut h, &work).await.is_err());
        let current = h.owner.store.get(&key).unwrap();
        assert_eq!(current.name, "tw-project1-5");
        assert_eq!(current.authority.as_ref().unwrap().runtime, runtime);
        assert_eq!(current.workspace_image_revision.as_deref(), Some("image-2"));
        assert!(current.promotion.is_none());
        assert_eq!(current.replaced.len(), 1);
        assert_eq!(
            h.placement
                .calls()
                .iter()
                .filter(|call| *call == "create tw-project1-4")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn newer_workspace_image_replaces_only_the_uncommitted_target() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = standard_workspace(&mut h);
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.config.workspace_image_revision = Some("image-2".into());
    *h.placement.transfer_fails.lock().unwrap() = true;
    let work = json!({"kind":"workspace","projectId":"project-1", "organizationId":"org-1","generation":3});
    assert!(provision_workspace_complete(&mut h, &work).await.is_err());
    let first = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(first.name, "tw-project1");
    assert_eq!(
        first.promotion.as_ref().unwrap().target_name,
        "tw-project1-4"
    );
    h.owner.config.workspace_image_revision = Some("image-3".into());
    // Without the retained source, the destination could be the only remaining copy.
    let source = h
        .placement
        .sandboxes
        .lock()
        .unwrap()
        .remove("tw-project1")
        .unwrap();
    assert!(provision_workspace_complete(&mut h, &work).await.is_err());
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tw-project1-4")
    );
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert("tw-project1".into(), source);
    *h.placement.transfer_fails.lock().unwrap() = false;
    // Reproduce a cleanup acknowledged on the previous owner's pass.
    h.owner
        .store
        .update(&key, |mut record| {
            record.pending_deletion = Some(state::PendingDeletion {
                name: "tw-project1-4".into(),
                sandbox_id: "tw-project1-4-id".into(),
                request_id: "earlier-target-cleanup".into(),
                acknowledged: true,
                retires: false,
            });
            record
        })
        .unwrap();
    // The first pass retargets; the next refuses activation after the new target commits.
    assert!(provision_workspace_complete(&mut h, &work).await.is_ok());
    assert!(provision_workspace_complete(&mut h, &work).await.is_err());
    let current = h.owner.store.get(&key).unwrap();
    assert_eq!(current.name, "tw-project1-5");
    assert_eq!(current.workspace_image_revision.as_deref(), Some("image-3"));
    assert!(current.promotion.is_none());
    assert!(current.pending_deletion.is_none());
    let retained: Record = serde_json::from_value(current.replaced[0].clone()).unwrap();
    assert!(retained.pending_deletion.is_none());
    assert_eq!(current.replaced.len(), 1);
    assert!(
        !h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tw-project1-4")
    );
    let requests = h.placement.create_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0], requests[1]);
}

#[tokio::test]
async fn a_transfer_retargets_when_the_workspace_image_changes_again() {
    use crate::openshell::runtime::Runtime;
    for runtime in [Runtime::Standard, Runtime::Docker] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let key = standard_workspace(&mut h);
        h.owner
            .store
            .update(&key, |record| Record {
                authority: Some(Authority {
                    runtime,
                    ..record.authority.unwrap()
                }),
                ..record
            })
            .unwrap();
        h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
        h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
        // A transfer to image-2 allocates its target and then stops before committing.
        h.owner.config.workspace_image_revision = Some("image-2".into());
        *h.placement.restore_definitions_fails.lock().unwrap() = true;
        let work = json!({"kind":"workspace","projectId":"project-1",
            "organizationId":"org-1","generation":3});
        assert!(provision_workspace_complete(&mut h, &work).await.is_err());
        let stale = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
        assert_eq!(stale.target_name, "tw-project1-4");
        assert_eq!(stale.workspace_image_revision.as_deref(), Some("image-2"));
        // A fixed release replaces image-2 before the transfer commits.
        h.owner.config.workspace_image_revision = Some("image-3".into());
        *h.placement.restore_definitions_fails.lock().unwrap() = false;
        assert!(provision_workspace_complete(&mut h, &work).await.is_ok());
        let intent = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
        assert_eq!(intent.workspace_image_revision.as_deref(), Some("image-3"));
        assert_ne!(intent.target_name, "tw-project1-4");
        assert!(intent.target_id.is_none());
        assert!(
            !h.placement
                .sandboxes
                .lock()
                .unwrap()
                .contains_key("tw-project1-4")
        );
        // The workspace still lives in its source until the new transfer commits.
        assert_eq!(h.owner.store.get(&key).unwrap().name, "tw-project1");
        // This fixture refuses activation, after the fully transferred target is committed.
        assert!(provision_workspace_complete(&mut h, &work).await.is_err());
        let current = h.owner.store.get(&key).unwrap();
        assert_eq!(current.name, intent.target_name);
        assert_eq!(current.workspace_image_revision.as_deref(), Some("image-3"));
        assert!(current.promotion.is_none());
    }
}

// Code checkpoints: a replacement sandbox receives the thread's last checkpoint
// in its boot, as parts the entry's restore reassembles and verifies.

const CODE: &str = "/sandbox/.system-minion/boot/code";

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=m",
            "-c",
            "user.email=m@x",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
}

/// A real two-part checkpoint of a thread's application with uncommitted work.
fn archive(root: &Path) -> crate::code_checkpoint::Archive {
    let app = root.join("app");
    std::fs::create_dir_all(&app).unwrap();
    git(&app, &["init", "-q", "-b", "main"]);
    std::fs::write(app.join("index.js"), "v1\n").unwrap();
    git(&app, &["add", "-A"]);
    git(&app, &["commit", "-qm", "Example application"]);
    std::fs::write(app.join("index.js"), "uncommitted\n").unwrap();
    // Incompressible, so the archive needs a second part.
    let mut state: u64 = 7;
    let noise: Vec<u8> = (0..crate::code_checkpoint::PART_BYTES + 1024)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u8
        })
        .collect();
    std::fs::write(app.join("asset.bin"), noise).unwrap();
    crate::code_checkpoint::capture(root).unwrap().unwrap()
}

fn checkpoint_part(part: usize, bytes: &[u8], corrupt: bool) -> Mock {
    use base64::Engine;
    use sha2::Digest;
    let sha = format!("{:x}", sha2::Sha256::digest(bytes));
    let mut data = bytes.to_vec();
    if corrupt {
        data[0] ^= 0xff;
    }
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(
            json!({"action":"thread_code_checkpoint","part":part}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"part":part,"sha256":sha,
            "data":base64::engine::general_purpose::STANDARD.encode(data)})),
        )
}

async fn placed(
    corrupt: bool,
) -> (
    Harness,
    Result<()>,
    crate::code_checkpoint::Archive,
    tempfile::TempDir,
) {
    let work = tempfile::tempdir().unwrap();
    let archive = archive(&work.path().join("lost"));
    let parts: Vec<&[u8]> = archive
        .bytes
        .chunks(crate::code_checkpoint::PART_BYTES)
        .collect();
    assert_eq!(parts.len(), 2);
    let mocks = parts
        .iter()
        .enumerate()
        .map(|(i, p)| checkpoint_part(i, p, corrupt && i == 1))
        .collect();
    let h = Harness::thread(None, mocks).await;
    let activation = json!({"codeCheckpoint":{"id":"checkpoint-1","digest":archive.digest,
        "size":archive.bytes.len(),"parts":2,"generation":3,"savedAt":"2026-11-03T00:00:00Z"}});
    let files = boot::Files::scratch(work.path().join("boot"));
    let authority = h.owner.authority(THREAD).unwrap();
    let result = h
        .owner
        .place_code_checkpoint(
            THREAD,
            &authority,
            "tm-thread1-4",
            "replacement",
            &files,
            &activation,
        )
        .await;
    (h, result, archive, work)
}

#[tokio::test]
async fn a_replacement_boot_carries_the_checkpoint_its_entry_restores() {
    let (h, result, _, work) = placed(false).await;
    result.unwrap();
    let fetched: Vec<Value> = h.sent("thread_code_checkpoint").await;
    assert_eq!(fetched.len(), 2);
    assert!(
        fetched
            .iter()
            .all(|b| b["threadId"] == THREAD && b["checkpointId"] == "checkpoint-1")
    );
    // Reassemble what reached the sandbox and run the entry's restore on it.
    let guest = work.path().join("guest-code");
    std::fs::create_dir_all(&guest).unwrap();
    let mut names = vec![];
    for (remote, bytes) in h.placement.uploads.lock().unwrap().iter() {
        let name = remote
            .strip_prefix(&format!("{CODE}/"))
            .expect("uploaded under boot/code");
        names.push(name.to_owned());
        std::fs::write(guest.join(name), bytes).unwrap();
    }
    names.sort();
    assert_eq!(names, ["checkpoint.json", "part-0000", "part-0001"]);
    let sandbox = work.path().join("replacement");
    std::fs::create_dir_all(&sandbox).unwrap();
    let report = crate::code_checkpoint::restore(&guest, &sandbox);
    assert_eq!(report["status"], "restored", "{report}");
    assert_eq!(
        std::fs::read_to_string(sandbox.join("app/index.js")).unwrap(),
        "uncommitted\n"
    );
}

#[tokio::test]
async fn a_corrupt_part_is_refused_before_anything_reaches_the_sandbox() {
    let (h, result, _, _work) = placed(true).await;
    assert!(result.unwrap_err().to_string().contains("corrupt"));
    assert!(h.placement.uploads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_boot_without_a_checkpoint_fetches_and_uploads_nothing() {
    let work = tempfile::tempdir().unwrap();
    let h = Harness::thread(None, vec![]).await;
    let files = boot::Files::scratch(work.path().join("boot"));
    let authority = h.owner.authority(THREAD).unwrap();
    for activation in [json!({}), json!({"codeCheckpoint":null})] {
        h.owner
            .place_code_checkpoint(THREAD, &authority, NAME, SANDBOX, &files, &activation)
            .await
            .unwrap();
    }
    assert!(h.sent("thread_code_checkpoint").await.is_empty());
    assert!(h.placement.uploads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_boot_places_the_previews_studio_restores() {
    let work = tempfile::tempdir().unwrap();
    let h = Harness::thread(None, vec![]).await;
    let files = boot::Files::scratch(work.path().join("boot"));
    let authority = h.owner.authority(THREAD).unwrap();
    // Studio requires every declaration's start command, so each restored preview
    // names one; an agent port is never restored.
    let activation = json!({"previews":[
        {"port":3000,"name":"web","start":"cd /sandbox/app && npm run dev"},
        {"port":4000,"name":"api","start":"cd /sandbox/api && npm start"},
        {"port":18785,"name":"agent","start":"system-agent serve"}]});
    h.owner
        .place_previews(THREAD, &authority, NAME, SANDBOX, &files, &activation)
        .await
        .unwrap();
    let uploads = h.placement.uploads.lock().unwrap().clone();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, "/sandbox/.system-minion/boot/previews.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&uploads[0].1).unwrap(),
        json!([
            {"port":3000,"name":"web","start":"cd /sandbox/app && npm run dev"},
            {"port":4000,"name":"api","start":"cd /sandbox/api && npm start"}
        ])
    );
    let journal = std::fs::read_to_string(h._root.path().join("owner-journal.jsonl")).unwrap();
    let placed: Value = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["event"] == "previews_placed")
        .unwrap();
    assert_eq!(placed["threadId"], THREAD);
    assert_eq!(placed["previews"], 2);
}

#[tokio::test]
async fn a_boot_with_no_previews_places_none() {
    let work = tempfile::tempdir().unwrap();
    let h = Harness::thread(None, vec![]).await;
    let files = boot::Files::scratch(work.path().join("boot"));
    let authority = h.owner.authority(THREAD).unwrap();
    for activation in [json!({}), json!({"previews":[]})] {
        h.owner
            .place_previews(THREAD, &authority, NAME, SANDBOX, &files, &activation)
            .await
            .unwrap();
    }
    assert!(h.placement.uploads.lock().unwrap().is_empty());
    assert!(!files.path("previews.json").exists());
}

#[tokio::test]
async fn docker_request_is_seen_even_after_the_agent_process_exits() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record
        })
        .unwrap();
    let request = uuid::Uuid::new_v4().to_string();
    h.placement
        .docker_requests
        .lock()
        .unwrap()
        .push(request.clone());
    *h.placement.docker_trigger.lock().unwrap() = Some("docker compose up -d".into());
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    let fenced = h.sent("lost").await;
    assert_eq!(fenced.len(), 1);
    assert_eq!(fenced[0]["move"], "docker", "a planned move, not a loss");
    assert_eq!(
        fenced[0]["trigger"], "docker compose up -d",
        "what asked for Docker"
    );
    let source = h.owner.store.get(THREAD).unwrap();
    assert_eq!(source.sandbox_id.as_deref(), Some(SANDBOX));
    assert_eq!(
        source.authority.as_ref().unwrap().runtime,
        Runtime::Standard
    );
    assert_eq!(source.promotion.as_ref().unwrap().requests, [request]);
    assert!(
        h.placement.calls().is_empty(),
        "detection must not replay a command"
    );
}

#[tokio::test]
async fn a_sandbox_that_ran_out_of_memory_steps_up_to_large_and_stops_there() {
    use super::delivery::size::Size;
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record
        })
        .unwrap();
    *h.placement.start_image.lock().unwrap() = Some(stale_base_report());
    *h.placement.oom_kills.lock().unwrap() = Some(1);
    // Only a runtime whose operator declared the sizes steps up.
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    assert!(h.sent("lost").await.is_empty());
    h.owner.config.step_up_runtimes = vec![Runtime::Standard];
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.next_check.clear();
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    let lost = h.sent("lost").await;
    assert_eq!(lost.len(), 1);
    assert_eq!(
        lost[0]["stepUp"],
        json!({"from":"standard","to":"large","because":"out_of_memory"})
    );
    assert!(
        lost[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("The sandbox ran out of memory and moves up to Large")
    );
    let intent = h
        .owner
        .store
        .get(THREAD)
        .unwrap()
        .promotion
        .clone()
        .unwrap();
    assert!(intent.step_up && intent.requests.is_empty());
    assert_eq!(intent.size, Some(Size::Large));
    let create = intent.create.unwrap();
    assert_eq!(create.template, "thread-minion-large");
    assert_eq!(
        (create.authority.runtime, create.authority.size),
        (Runtime::Standard, Size::Large)
    );
    // The journaled transfer places the Large sandbox and switches over to it.
    let mut work = desired("run", "lost");
    work["projectId"] = "8aa4ead3-395c-4c4c-b8cc-c7e132df1dcf".into();
    let _ = converge_complete(&mut h, &work).await;
    assert!(
        h.placement
            .created_templates
            .lock()
            .unwrap()
            .contains(&("tm-thread1-4".to_owned(), "thread-minion-large".to_owned())),
        "{:?}",
        h.placement.created_templates.lock().unwrap()
    );
    let moved = h.owner.store.get(THREAD).unwrap().clone();
    assert_eq!(moved.name, "tm-thread1-4");
    assert!(moved.promotion.is_none());
    let authority = moved.authority.unwrap();
    assert_eq!(
        (authority.runtime, authority.size),
        (Runtime::Standard, Size::Large)
    );
    let activate = h.sent("activate").await;
    assert_eq!(activate[0]["sandboxId"], "tm-thread1-4-id");
    // Studio hears that the files came along, so the agent is not told that they are lost.
    assert_eq!(
        activate[0]["disk"],
        json!({"origin": "copied", "from": SANDBOX})
    );
    // A step-up keeps its runtime: its start never reads as a move to Docker.
    assert_eq!(activate[0]["startImage"]["promoted"], false);
    // Large is the ceiling for now: running out of memory again moves nothing.
    h.placement.sandboxes.lock().unwrap().insert(
        "tm-thread1-4".into(),
        ("tm-thread1-4-id".into(), Phase::Ready),
    );
    let mut ready = desired("run", "ready");
    ready["generation"] = 4.into();
    h.owner.next_check.clear();
    let _ = h.owner.converge(&ready).await;
    assert_eq!(h.sent("lost").await.len(), 1);
}

#[tokio::test]
async fn a_step_up_keeps_its_runtime_and_needs_no_docker_daemon() {
    use super::delivery::size::Size;
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner.config.step_up_runtimes = vec![Runtime::Docker];
    *h.placement.oom_kills.lock().unwrap() = Some(2);
    // A local Docker-runtime sandbox has no Docker daemon of its own.
    *h.placement.docker_cli_missing.lock().unwrap() = true;
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    assert_eq!(h.sent("lost").await.len(), 1);
    let mut work = desired("run", "lost");
    work["projectId"] = "8aa4ead3-395c-4c4c-b8cc-c7e132df1dcf".into();
    let _ = converge_complete(&mut h, &work).await;
    let moved = h.owner.store.get(THREAD).unwrap().clone();
    assert!(moved.promotion.is_none(), "{:?}", moved.promotion);
    let authority = moved.authority.unwrap();
    assert_eq!(
        (authority.runtime, authority.size),
        (Runtime::Docker, Size::Large)
    );
}

#[tokio::test]
async fn a_thread_that_ends_before_its_step_up_starts_drops_the_move() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![lifecycle("lost", 200), lifecycle("retired", 200)],
    )
    .await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record
        })
        .unwrap();
    h.owner.config.step_up_runtimes = vec![Runtime::Standard];
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    *h.placement.oom_kills.lock().unwrap() = Some(1);
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    let intent = h
        .owner
        .store
        .get(THREAD)
        .unwrap()
        .promotion
        .clone()
        .unwrap();
    assert_eq!(intent.admission_started, Some(false));
    // The work finished before the move began: the thread retires, nothing is moved.
    let mut retire = desired("retire", "lost");
    retire["sandboxId"] = SANDBOX.into();
    h.owner.converge(&retire).await.unwrap();
    assert!(!h.owner.store.records.contains_key(THREAD));
    assert_eq!(h.sent("retired").await.len(), 1);
    assert!(h.placement.created_templates.lock().unwrap().is_empty());
    assert!(h.placement.calls().contains(&format!("delete {NAME}")));
}

#[tokio::test]
async fn failed_docker_transfer_keeps_the_source_and_discards_the_uncommitted_target() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let create = h
        .owner
        .promotion_create(
            &source,
            &desired("run", "lost"),
            false,
            "tm-thread1-4",
            false,
        )
        .unwrap();
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: "tm-thread1-4".into(),
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    *h.placement.transfer_fails.lock().unwrap() = true;
    assert!(
        converge_complete(&mut h, &desired("run", "lost"))
            .await
            .is_err()
    );
    let first = h.owner.store.get(THREAD).unwrap().clone();
    assert_eq!(first.name, NAME);
    assert_eq!(first.sandbox_id.as_deref(), Some(SANDBOX));
    assert_eq!(first.authority.as_ref().unwrap().runtime, Runtime::Standard);
    assert_eq!(
        first.promotion.as_ref().unwrap().target_id.as_deref(),
        Some("tm-thread1-4-id")
    );
    assert!(h.sent("activate").await.is_empty());
    assert_eq!(h.placement.sandboxes.lock().unwrap()[NAME].1, Phase::Ready);
    assert!(h.placement.calls().windows(3).any(|calls| calls
        == [
            format!("transfer {NAME} tm-thread1-4"),
            format!("start {NAME}"),
            format!("thaw {NAME}"),
        ]));
    // Reconcile a process loss after quiescence but before source recovery.
    h.placement.set(NAME, SANDBOX, Phase::Other).unwrap();
    assert!(
        converge_complete(&mut h, &desired("run", "lost"))
            .await
            .is_ok()
    );
    assert_eq!(
        h.placement
            .calls()
            .iter()
            .filter(|call| call.as_str() == "create tm-thread1-4")
            .count(),
        1
    );
    let retry = h.owner.store.get(THREAD).unwrap();
    assert_eq!(retry.name, first.name);
    assert_eq!(retry.sandbox_id, first.sandbox_id);
    assert_eq!(
        retry.promotion.as_ref().unwrap().target_name,
        "tm-thread1-5"
    );
    assert!(retry.promotion.as_ref().unwrap().target_id.is_none());
    assert!(
        !h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tm-thread1-4")
    );
}

#[tokio::test]
async fn promotion_places_the_docker_successor_from_the_standard_template() {
    use crate::openshell::runtime::Runtime;
    const PROJECT: &str = "8aa4ead3-395c-4c4c-b8cc-c7e132df1dcf";
    {
        let template = "thread-minion";
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let mut source = h.owner.store.get(THREAD).unwrap().clone();
        source.authority.as_mut().unwrap().runtime = Runtime::Standard;
        let create = h
            .owner
            .promotion_create(
                &source,
                &desired("run", "lost"),
                false,
                "tm-thread1-4",
                false,
            )
            .unwrap();
        h.owner
            .store
            .update(THREAD, |mut record| {
                record.authority.as_mut().unwrap().runtime = Runtime::Standard;
                record.promotion = Some(state::Promotion {
                    target_name: "tm-thread1-4".into(),
                    target_id: None,
                    generation: 4,
                    requests: vec![uuid::Uuid::new_v4().to_string()],
                    workspace_image_revision: None,
                    create: Some(create),
                    size: None,
                    step_up: false,
                    admission_started: None,
                    refused_targets: Vec::new(),
                    identity: None,
                    refused_creates: 0,
                    unready_sources: 0,
                    trigger: None,
                    capacity_wait: None,
                });
                record
            })
            .unwrap();
        let mut work = desired("run", "lost");
        work["projectId"] = PROJECT.into();
        let _ = h.owner.converge(&work).await;
        assert!(
            h.placement
                .created_templates
                .lock()
                .unwrap()
                .contains(&("tm-thread1-4".to_owned(), template.to_owned())),
            "standard template: {:?}",
            h.placement.created_templates.lock().unwrap()
        );
    }
}

/// Foundry, 27 November: the gateway refused the Docker successor's policy, then
/// refused every replay of that request ("admitted but has no confirmed replayable
/// success"). The thread stayed lost for hours. A refused create takes the next name.
#[tokio::test]
async fn a_refused_promotion_create_retries_under_the_next_name_with_a_fresh_request() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let create = h
        .owner
        .promotion_create(
            &source,
            &desired("run", "lost"),
            false,
            "tm-thread1-4",
            false,
        )
        .unwrap();
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: "tm-thread1-4".into(),
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    let work = desired("run", "lost");
    *h.placement.create_refused.lock().unwrap() = true;
    assert!(h.owner.converge(&work).await.is_err());
    let promotion = h
        .owner
        .store
        .get(THREAD)
        .unwrap()
        .promotion
        .clone()
        .unwrap();
    assert_eq!(promotion.target_name, "tm-thread1-5");
    assert!(promotion.target_id.is_none(), "nothing was placed");
    let renewed = promotion.create.as_ref().unwrap();
    assert_eq!(renewed.target_name, "tm-thread1-5");
    *h.placement.create_refused.lock().unwrap() = false;
    let _ = h.owner.converge(&work).await;
    let requests = h.placement.create_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_ne!(
        requests[0], requests[1],
        "the refused request is not replayed"
    );
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tm-thread1-5"),
        "the move places its successor under the next name"
    );
}

/// Foundry, 27 November: a release changed the Docker policy while a move waited, and
/// access denied the saved create on every attempt ("placement differs from the
/// operator-pinned template and policy"). The move takes the next name with today's policy.
#[tokio::test]
async fn a_waiting_move_whose_policy_changed_retries_under_the_next_name_with_todays_policy() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let mut create = h
        .owner
        .promotion_create(
            &source,
            &desired("run", "lost"),
            false,
            "tm-thread1-4",
            false,
        )
        .unwrap();
    let current = create.policy.clone();
    create.policy = system_sandbox_placement_policy::SandboxPolicy::parse(
        "version: 1\nnetwork_policies:\n  model:\n    name: model\n    binaries:\n      - {path: /**}\n    endpoints:\n      - {host: openrouter.ai, port: 443, tls: skip}\n",
    )
    .unwrap()
    .encode_to_vec();
    assert_ne!(create.policy, current);
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: "tm-thread1-4".into(),
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: Some(true),
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    let work = desired("run", "lost");
    let _ = h.owner.converge(&work).await;
    let promotion = h
        .owner
        .store
        .get(THREAD)
        .unwrap()
        .promotion
        .clone()
        .unwrap();
    assert_eq!(promotion.target_name, "tm-thread1-5");
    assert_eq!(promotion.create.as_ref().unwrap().policy, current);
    assert!(
        h.placement.create_requests.lock().unwrap().is_empty(),
        "the stale create is never sent"
    );
    let _ = h.owner.converge(&work).await;
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tm-thread1-5"),
        "the move places its successor with today's policy"
    );
}

/// Foundry hosted, 27 Nov 2026: a team workspace's saved create listed an OpenRouter
/// connection that was later revoked. Studio refused every placement naming it, the
/// owner parked the workspace and replayed the frozen create after each restart.
/// A saved create whose providers are no longer selected is rebuilt from today's
/// selection: the hosted default takes the removed provider's place, and a provider
/// the member chose that is still selected stays. It never refuses or parks.
#[tokio::test]
async fn a_waiting_move_drops_a_provider_that_is_no_longer_selected() {
    use crate::openshell::runtime::Runtime;
    const REVOKED: &str = "system-provider-12e4a2560123456789abcdef01234567";
    const CHOSEN: &str = "system-provider-0123456789abcdef0123456789abcdef";
    const HOSTED: &str = "vertex-local";
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    h.owner.config.model_provider = Some(HOSTED.into());
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let mut selected = desired("run", "lost");
    selected["modelProviders"] = json!([REVOKED, CHOSEN]);
    let create = h
        .owner
        .promotion_create(&source, &selected, false, "tm-thread1-4", false)
        .unwrap();
    assert!(create.providers.iter().any(|provider| provider == REVOKED));
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: "tm-thread1-4".into(),
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: Some(true),
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    // The connection is unselected: Studio's desired state no longer lists it.
    let mut work = desired("run", "lost");
    work["modelProviders"] = json!([CHOSEN]);
    work["providerRevision"] = json!(2);
    let renewed = h.owner.converge(&work).await;
    assert!(
        renewed.is_ok(),
        "a stale create is renewed, not a failure: {renewed:?}"
    );
    let promotion = h
        .owner
        .store
        .get(THREAD)
        .unwrap()
        .promotion
        .clone()
        .unwrap();
    assert_eq!(promotion.target_name, "tm-thread1-5");
    let providers = &promotion.create.as_ref().unwrap().providers;
    assert!(
        !providers.iter().any(|provider| provider == REVOKED),
        "{providers:?}"
    );
    assert!(
        providers.iter().any(|provider| provider == HOSTED),
        "the hosted default takes its place: {providers:?}"
    );
    assert!(
        providers.iter().any(|provider| provider == CHOSEN),
        "an explicit choice that is still selected stays: {providers:?}"
    );
    assert!(
        h.placement.create_requests.lock().unwrap().is_empty(),
        "the create naming the revoked provider is never sent"
    );
    let _ = h.owner.converge(&work).await;
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tm-thread1-5"),
        "the move places its successor with today's providers"
    );
    // The source lets go of the revoked provider too: it blocks its deletion otherwise.
    let released: Vec<String> = h
        .placement
        .calls()
        .into_iter()
        .filter(|call| call.starts_with(&format!("release {NAME} [")))
        .collect();
    assert!(
        !released.is_empty() && released.iter().all(|call| !call.contains(REVOKED)),
        "{released:?}"
    );
}

/// Foundry, 27 November: the gateway restarted mid-create, so the move's create was
/// admitted and a sandbox stood under the target name, but every replay was refused
/// ("admitted but has no confirmed replayable success"). The owner records that
/// sandbox as its own orphan, deletes it and places the move under the next name.
#[tokio::test]
async fn a_refused_replay_with_a_sandbox_under_the_name_deletes_it_and_moves_on() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let create = h
        .owner
        .promotion_create(
            &source,
            &desired("run", "lost"),
            false,
            "tm-thread1-4",
            false,
        )
        .unwrap();
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: "tm-thread1-4".into(),
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: Some(true),
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert("tm-thread1-4".into(), ("orphan-id".into(), Phase::Stopped));
    let work = desired("run", "lost");
    *h.placement.create_uncertain.lock().unwrap() = true;
    assert!(h.owner.converge(&work).await.is_err());
    let promotion = h
        .owner
        .store
        .get(THREAD)
        .unwrap()
        .promotion
        .clone()
        .unwrap();
    assert_eq!(promotion.target_id.as_deref(), Some("orphan-id"));
    assert!(!promotion.create.as_ref().unwrap().reusable);
    *h.placement.create_uncertain.lock().unwrap() = false;
    for _ in 0..3 {
        let _ = h.owner.converge(&work).await;
    }
    let sandboxes = h.placement.sandboxes.lock().unwrap().clone();
    assert!(
        !sandboxes.contains_key("tm-thread1-4"),
        "the orphan is deleted: {sandboxes:?}"
    );
    assert!(
        sandboxes.contains_key("tm-thread1-5"),
        "the move continues under the next name: {sandboxes:?}"
    );
}

fn stale_base_report() -> Value {
    json!({"source": "thread-image", "reason": "stale-base",
        "image": format!("registry.example/thread-minion@sha256:{}", "c".repeat(64))})
}

#[tokio::test]
async fn a_new_sandbox_activates_with_the_start_image_access_reported() {
    let mut h = Harness::thread(None, vec![lifecycle("activate", 409)]).await;
    *h.placement.start_image.lock().unwrap() = Some(stale_base_report());
    let _ = h.owner.converge(&desired("run", "lost")).await;
    let activate = h.sent("activate").await;
    assert_eq!(activate[0]["sandboxId"], "tm-thread1-4-id");
    assert_eq!(activate[0]["disk"], json!({"origin": "empty"}));
    assert_eq!(
        activate[0]["startImage"],
        json!({"report": stale_base_report(), "promoted": false})
    );
    // Studio refused this activation, so the report waits for the next one.
    assert_eq!(
        h.owner.store.get(THREAD).unwrap().start_image,
        Some(state::StartImage {
            sandbox_id: "tm-thread1-4-id".into(),
            report: stale_base_report(),
            promoted: false,
        })
    );
}

#[tokio::test]
async fn an_accepted_activation_clears_the_report_and_a_reused_sandbox_sends_none() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("activate", 409)]).await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.start_image = Some(state::StartImage {
                sandbox_id: "an-earlier-sandbox".into(),
                report: stale_base_report(),
                promoted: false,
            });
            record
        })
        .unwrap();
    let _ = h.owner.converge(&desired("run", "suspended")).await;
    let activate = h.sent("activate").await;
    assert_eq!(activate[0]["sandboxId"], SANDBOX);
    assert!(activate[0].get("startImage").is_none(), "{activate:?}");
    // Without a report, a new sandbox activates without one: never a guess.
    let mut h = Harness::thread(None, vec![lifecycle("activate", 409)]).await;
    let _ = h.owner.converge(&desired("run", "lost")).await;
    assert!(h.sent("activate").await[0].get("startImage").is_none());
}

#[tokio::test]
async fn a_docker_promotion_activates_with_the_successors_start_image() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let served = json!({"source": "thread-image", "reason": "standard-image",
        "image": format!("registry.example/thread-minion@sha256:{}", "1".repeat(64))});
    *h.placement.start_image.lock().unwrap() = Some(served.clone());
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let create = h
        .owner
        .promotion_create(
            &source,
            &desired("run", "lost"),
            false,
            "tm-thread1-4",
            false,
        )
        .unwrap();
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: "tm-thread1-4".into(),
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    let mut work = desired("run", "lost");
    work["projectId"] = "8aa4ead3-395c-4c4c-b8cc-c7e132df1dcf".into();
    let _ = converge_complete(&mut h, &work).await;
    let activate = h.sent("activate").await;
    assert_eq!(activate[0]["sandboxId"], "tm-thread1-4-id");
    assert_eq!(
        activate[0]["disk"],
        json!({"origin": "copied", "from": SANDBOX})
    );
    assert_eq!(
        activate[0]["startImage"],
        json!({"report": served, "promoted": true})
    );
}

/// A move copies the source's published provider references, which resolve only in
/// the source sandbox. The target's own are published before it becomes the thread's
/// sandbox (Foundry, 1 Dec 2026: Claude and Codex calls refused after a Docker move).
#[tokio::test]
async fn a_docker_promotion_publishes_the_targets_provider_references_before_activation() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let create = h
        .owner
        .promotion_create(
            &source,
            &desired("run", "lost"),
            false,
            "tm-thread1-4",
            false,
        )
        .unwrap();
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: "tm-thread1-4".into(),
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    let mut work = desired("run", "lost");
    work["projectId"] = "8aa4ead3-395c-4c4c-b8cc-c7e132df1dcf".into();
    let _ = converge_complete(&mut h, &work).await;
    let calls = h.placement.calls();
    let transfer = calls
        .iter()
        .position(|call| call.starts_with("transfer ") && call.ends_with(" tm-thread1-4"))
        .expect("the move copies into its target");
    let published = h.placement.published_references.lock().unwrap().clone();
    let (_, after) = published
        .iter()
        .find(|(name, _)| name == "tm-thread1-4")
        .expect("the target's own references are published");
    assert!(transfer < *after, "{calls:?} {published:?}");
    assert_eq!(h.sent("activate").await[0]["sandboxId"], "tm-thread1-4-id");
}

fn promotion_target(h: &mut Harness) -> (String, String) {
    use crate::openshell::runtime::Runtime;
    let name = "tm-thread1-4".to_owned();
    let id = "deleting-target".to_owned();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert(name.clone(), (id.clone(), Phase::Deleting));
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: name.clone(),
                target_id: Some(id.clone()),
                generation: 4,
                requests: vec!["interrupted-command".into()],
                workspace_image_revision: None,
                create: None,
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
    (name, id)
}

#[tokio::test(start_paused = true)]
async fn deleting_promotion_never_starts_or_reallocates_before_absence() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let (name, _) = promotion_target(&mut h);
    *h.placement.delete_pending.lock().unwrap() = true;
    assert!(h.owner.converge(&desired("run", "lost")).await.is_err());
    let record = h.owner.store.get(THREAD).unwrap();
    let intent = record.promotion.as_ref().unwrap();
    assert_eq!(intent.target_name, name);
    assert_eq!(intent.generation, 4);
    assert_eq!(intent.requests, ["interrupted-command"]);
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    assert_eq!(h.placement.calls(), [format!("delete {name}")]);
    assert!(record.pending_deletion.as_ref().unwrap().acknowledged);
    // A pending deletion remains authoritative even if the driver briefly reports Ready.
    h.placement
        .set(&name, "deleting-target", Phase::Ready)
        .unwrap();
    // A provider that still has the exact target can receive another journaled cleanup attempt.
    assert!(h.owner.converge(&desired("run", "lost")).await.is_err());
    let requests = h.placement.delete_requests.lock().unwrap();
    assert_ne!(requests[0], requests[1]);
}

#[tokio::test]
async fn deleting_cleanup_replays_transport_failure_but_not_a_received_rejection() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let (name, id) = promotion_target(&mut h);
    let authority = Authority {
        runtime: crate::openshell::runtime::Runtime::Docker,
        ..h.owner.authority(THREAD).unwrap()
    };
    *h.placement.delete_transport_fails.lock().unwrap() = true;
    *h.placement.expected_delete_state.lock().unwrap() =
        Some(h._root.path().join("owner-state.json"));
    for attempt in 0..2 {
        if attempt == 1 {
            drop(h.owner);
            h.owner = reopened(
                config(h._root.path(), &h.system.uri(), &h._identity.path),
                h.placement.clone(),
            );
        }
        assert!(
            h.owner
                .delete_before_reallocation(THREAD, &authority, &name, &id)
                .await
                .is_err()
        );
    }
    let requests = h.placement.delete_requests.lock().unwrap().clone();
    assert_eq!(requests[0], requests[1]);
    assert!(
        !h.owner
            .store
            .get(THREAD)
            .unwrap()
            .pending_deletion
            .as_ref()
            .unwrap()
            .acknowledged
    );
    *h.placement.delete_transport_fails.lock().unwrap() = false;
    *h.placement.delete_rejected.lock().unwrap() = true;
    assert!(
        h.owner
            .delete_before_reallocation(THREAD, &authority, &name, &id)
            .await
            .is_err()
    );
    assert!(
        h.owner
            .store
            .get(THREAD)
            .unwrap()
            .pending_deletion
            .as_ref()
            .unwrap()
            .acknowledged
    );
    assert!(
        h.owner
            .delete_before_reallocation(THREAD, &authority, &name, &id)
            .await
            .is_err()
    );
    let requests = h.placement.delete_requests.lock().unwrap();
    assert_eq!(requests[1], requests[2]);
    assert_ne!(requests[2], requests[3]);
}

#[tokio::test(start_paused = true)]
async fn slow_cleanup_yields_without_replaying_or_forgetting_the_request() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let (name, id) = promotion_target(&mut h);
    let authority = h.owner.authority(THREAD).unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.placement.delete_gate.lock().unwrap() = Some(gate.clone());
    for _ in 0..2 {
        let error = h
            .owner
            .delete_before_reallocation(THREAD, &authority, &name, &id)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("still in flight"));
        assert!(
            h.owner
                .store
                .get(THREAD)
                .unwrap()
                .pending_deletion
                .is_some()
        );
    }
    assert_eq!(h.placement.delete_requests.lock().unwrap().len(), 1);
    assert_eq!(
        h.owner
            .store
            .get(THREAD)
            .unwrap()
            .promotion
            .as_ref()
            .unwrap()
            .target_name,
        name
    );
    gate.notify_one();
    h.owner
        .delete_before_reallocation(THREAD, &authority, &name, &id)
        .await
        .unwrap();
    assert!(
        h.owner
            .store
            .get(THREAD)
            .unwrap()
            .pending_deletion
            .is_none()
    );
    assert!(h.owner.deletions.is_empty());
    assert_eq!(h.placement.delete_requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn deleting_promotion_advances_only_physical_name_after_confirmed_absence() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let (name, _) = promotion_target(&mut h);
    h.owner.converge(&desired("run", "lost")).await.unwrap();
    let record = h.owner.store.get(THREAD).unwrap();
    let intent = record.promotion.as_ref().unwrap();
    assert_eq!(intent.target_name, "tm-thread1-5");
    assert_eq!(intent.target_id, None);
    assert_eq!(intent.generation, 4);
    assert_eq!(intent.requests, ["interrupted-command"]);
    assert_eq!(record.name, NAME);
    assert!(record.pending_deletion.is_none());
    assert_eq!(h.placement.calls(), [format!("delete {name}")]);
    *h.placement.transfer_fails.lock().unwrap() = true;
    assert!(
        converge_complete(&mut h, &desired("run", "lost"))
            .await
            .is_err()
    );
    assert!(h.placement.calls().contains(&"create tm-thread1-5".into()));
    assert_eq!(
        h.owner
            .store
            .get(THREAD)
            .unwrap()
            .promotion
            .as_ref()
            .unwrap()
            .generation,
        4
    );
}

#[tokio::test]
async fn unknown_or_replaced_promotion_target_never_starts_deletes_or_reallocates() {
    for replaced in [false, true] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let (name, _) = promotion_target(&mut h);
        if replaced {
            h.placement
                .sandboxes
                .lock()
                .unwrap()
                .get_mut(&name)
                .unwrap()
                .0 = "foreign".into();
        } else {
            *h.placement.unreachable.lock().unwrap() = true;
        }
        let before = h.owner.store.get(THREAD).unwrap().clone();
        assert!(h.owner.converge(&desired("run", "lost")).await.is_err());
        assert_eq!(h.owner.store.get(THREAD).unwrap(), &before);
        assert!(h.placement.calls().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn deleting_initial_thread_and_workspace_wait_without_start_or_create() {
    for workspace in [false, true] {
        let mut h = Harness::thread(Some(Phase::Deleting), vec![]).await;
        let mut work = desired("run", "lost");
        if workspace {
            let mut record = h.owner.store.get(THREAD).unwrap().clone();
            record.kind = Some("workspace".into());
            h.owner.store.remove(THREAD).unwrap();
            h.owner
                .store
                .put(&workspace_key("project-1"), record)
                .unwrap();
            work["kind"] = json!("workspace");
            work["projectId"] = json!("project-1");
        }
        *h.placement.delete_pending.lock().unwrap() = true;
        assert!(h.owner.converge(&work).await.is_err());
        assert_eq!(h.placement.calls(), [format!("delete {NAME}")]);
        let key = if workspace {
            workspace_key("project-1")
        } else {
            THREAD.into()
        };
        let record = h.owner.store.get(&key).unwrap();
        assert_eq!(record.name, NAME);
        assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
        assert_eq!(record.generation, Some(3));
        assert!(record.pending_deletion.is_some());
    }
}

#[tokio::test]
async fn uncertain_failed_workspace_records_cleanup_before_advancing_name() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
    let key = workspace_key("project-1");
    let mut record = h.owner.store.get(THREAD).unwrap().clone();
    record.kind = Some("workspace".into());
    record.sandbox_id = None;
    record.creation_request_id = Some(uuid::Uuid::new_v4().to_string());
    h.owner.store.remove(THREAD).unwrap();
    h.owner.store.put(&key, record).unwrap();
    *h.placement.expected_delete_state.lock().unwrap() =
        Some(h._root.path().join("owner-state.json"));
    let work = json!({"kind":"workspace","projectId":"project-1", "organizationId":"org-1", "generation":3});
    assert!(provision_workspace_complete(&mut h, &work).await.is_err());
    assert_eq!(h.placement.calls(), [format!("delete {NAME}")]);
    let after = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(after.sandbox_id.as_deref(), Some(SANDBOX));
    assert!(after.pending_deletion.is_none());
    // Absence now permits a new physical allocation, not replay of the failed create.
    assert!(provision_workspace_complete(&mut h, &work).await.is_err());
    assert_eq!(
        h.placement.calls(),
        [format!("delete {NAME}"), "create tm-thread1-4".into()]
    );
    assert_ne!(
        h.owner.store.get(&key).unwrap().creation_request_id,
        after.creation_request_id
    );
}

// Readiness waits run off the convergence loop.

/// The binding generation 4 booted, and the one generation 3 left behind.
const BINDING_4: &str = "00000000-0000-4000-8000-000000000004";
const BINDING_3: &str = "00000000-0000-4000-8000-000000000003";

/// The `binding.json` an agent serving `binding` loaded, as the owner wrote it.
fn served(binding: &str, generation: u64) -> Value {
    json!({"bindingId":binding,"kind":"thread","threadId":"00000000-0000-4000-8000-0000000000aa",
        "workspaceId":"00000000-0000-4000-8000-0000000000bb","provider":"openshell",
        "sandboxId":SANDBOX,"sandboxName":NAME,"generation":generation})
}

fn booted(thread: &str) -> Ready {
    Ready::Thread {
        thread: thread.into(),
        sandbox: SANDBOX.into(),
        generation: 4,
        binding: BINDING_4.into(),
        started: Instant::now(),
    }
}

fn starting(thread: &str) -> Value {
    json!({"kind":"thread","threadId":thread,"want":"run","phase":"starting","generation":4})
}

#[tokio::test]
async fn an_agent_that_never_answers_does_not_delay_other_environments() {
    let mut h = Harness::thread(None, vec![lifecycle("lost", 200)]).await;
    // Nothing listens: the fixed readiness wait for this port lasts minutes.
    h.owner
        .await_ready("thread-stuck", free_port(), booted("thread-stuck"), None);
    let started = Instant::now();
    assert!(
        h.owner
            .awaiting_boot(&starting("thread-stuck"), "thread-stuck")
    );
    h.owner.settle_boots().await;
    assert!(
        h.owner.booting.contains_key("thread-stuck"),
        "still waiting"
    );
    // Another environment converges at once instead of after the stuck wait.
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(h.sent("lost").await.len(), 1);
    assert!(started.elapsed() < Duration::from_secs(5));
    h.owner.booting.clear();
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_stopped_is_reported_lost_with_its_cause_at_once() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner
        .store
        .update(THREAD, |r| Record {
            generation: Some(4),
            binding_id: Some(BINDING_4.into()),
            ..r
        })
        .unwrap();
    // What entry.sh records when the agent exits at its start (13 Nov 2026).
    *h.placement.stopped.lock().unwrap() = Some(
        "exit status 2\nSystem startup configuration failed: Vertex requires the OpenShell \
         sandbox backend\n"
            .into(),
    );
    let started = tokio::time::Instant::now();
    h.owner
        .await_ready(THREAD, free_port(), booted(THREAD), None);
    tokio::time::timeout(boot::READY_WITHIN / 5, async {
        while !h.owner.booting[THREAD].probe.is_finished() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the wait ends before the readiness wait runs out");
    assert!(started.elapsed() <= boot::STOP_CHECK + Duration::from_secs(1));
    // The loss report is a real HTTP call: paused time would expire its timeout.
    tokio::time::resume();
    h.owner.settle_boots().await;
    let lost = h.sent("lost").await;
    assert_eq!(lost.len(), 1);
    assert_eq!(
        lost[0]["reason"],
        "the agent stopped before it served: exit status 2: System startup configuration \
         failed: Vertex requires the OpenShell sandbox backend"
    );
    assert_eq!(h.owner.losses(THREAD), 1);
}

#[tokio::test]
async fn a_long_loss_reason_is_cut_to_what_studio_accepts() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    let record = h.owner.store.get(THREAD).unwrap().clone();
    h.owner.exec_failing_since.insert(
        THREAD.into(),
        Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
    );
    // 300 characters of three bytes each; exec_failed keeps 200 of them.
    let error = anyhow::anyhow!("€".repeat(300));
    assert!(h.owner.exec_failed(THREAD, &record, 4, &error).await);
    let lost = h.sent("lost").await;
    let reason = lost[0]["reason"].as_str().unwrap();
    assert!(reason.len() <= 200, "{} bytes", reason.len());
    assert!(reason.starts_with("sandbox commands failed beyond the startup window: €"));
    assert!(reason.ends_with('…'));
}

#[tokio::test]
async fn a_changed_desired_state_ends_the_readiness_wait() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    h.owner
        .await_ready(THREAD, free_port(), booted(THREAD), None);
    let mut lost = starting(THREAD);
    lost["phase"] = json!("lost");
    assert!(!h.owner.awaiting_boot(&lost, THREAD));
    assert!(h.owner.booting.is_empty());
}

/// 14 Nov 2026: a release stopped an owner while a thread's first boot was under way,
/// and the stop waited for nothing. A stop now waits for the readiness wait a boot
/// holds, and ends when that wait ends.
#[tokio::test]
async fn a_stop_waits_for_the_readiness_wait_it_holds() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let hold = h.owner.drain.hold_boot();
    h.owner
        .await_ready(THREAD, free_port(), booted(THREAD), Some(hold));
    let finishing = tokio::spawn({
        let drain = h.owner.drain.clone();
        async move { drain.finish(drain::BOUND).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!finishing.is_finished(), "the readiness wait is held");
    h.owner.unforward(THREAD).await;
    let unfinished = tokio::time::timeout(Duration::from_secs(5), finishing)
        .await
        .expect("a cancelled wait releases the stop")
        .unwrap();
    assert_eq!(unfinished.boots, 0);
}

#[tokio::test]
async fn a_stopping_owner_starts_no_generation() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    h.owner.drain.finish(Duration::ZERO).await;
    for phase in ["lost", "requested", "suspended"] {
        h.owner.converge(&desired("run", phase)).await.unwrap();
    }
    for phase in ["requested", "lost", "suspended"] {
        let mut env = active_workspace();
        env["phase"] = json!(phase);
        h.owner.converge(&env).await.unwrap();
    }
    assert!(h.sent("activate").await.is_empty());
    assert!(h.sent("workspace_activate").await.is_empty());
    assert!(h.placement.calls().is_empty());
    let journal = std::fs::read_to_string(h._root.path().join("owner-journal.jsonl")).unwrap();
    let deferred = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "start_deferred")
        .count();
    assert_eq!(deferred, 6);
}

/// A workspace step that finishes while the owner stops boots no generation either.
#[tokio::test]
async fn a_stopping_owner_boots_no_workspace_after_a_step() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    let key = standard_workspace(&mut h);
    let mut work = active_workspace();
    work["phase"] = json!("suspended");
    h.owner.converge(&work).await.unwrap();
    assert!(h.owner.workspace_steps.contains_key(&key));
    h.owner.drain.finish(Duration::ZERO).await;
    complete_workspace_steps(&mut h, &work).await.unwrap();
    assert!(h.sent("workspace_activate").await.is_empty());
    let journal = std::fs::read_to_string(h._root.path().join("owner-journal.jsonl")).unwrap();
    assert!(
        journal
            .lines()
            .any(|line| line.contains("\"start_deferred\"")),
        "{journal}"
    );
}

#[tokio::test]
async fn an_answering_agent_is_reported_ready_before_a_later_pass() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("ready", 200)]).await;
    let agent = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/eve/v1/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&agent)
        .await;
    let principal: system_identity::Principal =
        serde_json::from_value(json!({"issuer":"https://system.example","subject":"studio"}))
            .unwrap();
    h.owner
        .store
        .update(THREAD, |r| Record {
            generation: Some(4),
            binding_id: Some(BINDING_4.into()),
            verify_key: Some("verify-key".into()),
            system_principal: Some(principal.clone()),
            ..r
        })
        .unwrap();
    h.owner
        .await_ready(THREAD, agent.address().port(), booted(THREAD), None);
    *h.placement.serving.lock().unwrap() = Some(served(BINDING_4, 4));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.owner.booting[THREAD].probe.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    h.owner.settle_boots().await;
    assert!(h.owner.booting.is_empty());
    let ready = h.sent("ready").await;
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["generation"], 4);
    assert!(h.owner.backoff.ready(THREAD, Instant::now()));
}

/// Hosted, 1 Dec 2026: an owner that ran out of memory restarted while its
/// environments were starting, and reported each lost ("starting with no boot in
/// progress"), rebooting every workspace at every restart. A generation whose agent
/// already serves its recorded binding is adopted and reported ready instead; one
/// serving another binding is still reported lost.
#[tokio::test]
async fn a_restarted_owner_adopts_a_boot_its_agent_already_serves() {
    for adopted in [true, false] {
        let mut h = Harness::thread(
            Some(Phase::Ready),
            vec![lifecycle("ready", 200), lifecycle("lost", 200)],
        )
        .await;
        let agent = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/eve/v1/health"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&agent)
            .await;
        let principal: system_identity::Principal =
            serde_json::from_value(json!({"issuer":"https://system.example","subject":"studio"}))
                .unwrap();
        h.owner
            .store
            .update(THREAD, |r| Record {
                port: agent.address().port(),
                generation: Some(4),
                binding_id: Some(BINDING_4.into()),
                verify_key: Some("verify-key".into()),
                system_principal: Some(principal.clone()),
                ..r
            })
            .unwrap();
        // The owner restarted after the boot: it holds no boot, its tunnels are open.
        h.owner.tunnels.insert(
            THREAD.into(),
            [tokio::spawn(async {}), tokio::spawn(async {})],
        );
        *h.placement.serving.lock().unwrap() = Some(if adopted {
            served(BINDING_4, 4)
        } else {
            served(BINDING_3, 3)
        });
        let mut starting = desired("run", "starting");
        starting["generation"] = json!(4);
        let converged = h.owner.converge(&starting).await;
        assert_eq!(converged.is_ok(), adopted, "adopted: {adopted}");
        if adopted {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !h.owner.booting[THREAD].probe.is_finished() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            h.owner.settle_boots().await;
            let ready = h.sent("ready").await;
            assert_eq!(ready.len(), 1);
            assert_eq!(ready[0]["generation"], 4);
            assert!(h.sent("lost").await.is_empty());
        } else {
            let lost = h.sent("lost").await;
            assert_eq!(lost.len(), 1);
            assert_eq!(lost[0]["reason"], "starting with no boot in progress");
        }
        assert!(
            !h.placement
                .calls()
                .iter()
                .any(|call| call.starts_with("stop")),
            "adopted: {adopted}"
        );
    }
}

#[tokio::test]
async fn a_ready_boot_is_published_while_another_workspace_stop_is_blocked() {
    for workspace in [false, true] {
        let action = if workspace {
            "workspace_ready"
        } else {
            "ready"
        };
        let subject = if workspace { "ready-project" } else { THREAD };
        let key = if workspace {
            workspace_key(subject)
        } else {
            subject.to_owned()
        };
        let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle(action, 200)]).await;
        let agent = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/eve/v1/health"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(25)))
            .mount(&agent)
            .await;
        h.owner
            .store
            .update(THREAD, |record| Record {
                generation: Some(4),
                binding_id: Some(BINDING_4.into()),
                verify_key: Some("verify-key".into()),
                system_principal: Some(
                    serde_json::from_value(json!({
                        "issuer":"https://system.example", "subject":"studio"
                    }))
                    .unwrap(),
                ),
                ..record
            })
            .unwrap();
        if workspace {
            let record = h.owner.store.get(THREAD).unwrap().clone();
            h.owner
                .store
                .put(
                    &key,
                    Record {
                        kind: Some("workspace".into()),
                        ..record
                    },
                )
                .unwrap();
        }
        let ready = if workspace {
            Ready::Workspace {
                project: subject.into(),
                sandbox: SANDBOX.into(),
                generation: 4,
                binding: BINDING_4.into(),
                started: Instant::now(),
            }
        } else {
            booted(THREAD)
        };
        *h.placement.serving.lock().unwrap() = Some(served(BINDING_4, 4));
        let slow = "workspace:slow-project";
        h.owner
            .store
            .put(
                slow,
                Record {
                    kind: Some("workspace".into()),
                    name: "tw-slow".into(),
                    sandbox_id: Some("slow-sandbox".into()),
                    generation: Some(3),
                    port: free_port(),
                    authority: Some(Authority::default()),
                    ..Record::default()
                },
            )
            .unwrap();
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .insert("tw-slow".into(), ("slow-sandbox".into(), Phase::Ready));
        *h.placement.stop_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Notify::new()));
        h.owner
            .await_ready(&key, agent.address().port(), ready, None);
        let authority = Authority::default();
        let converging = h.placement.stop(&authority, "tw-slow", "slow-sandbox");
        tokio::pin!(converging);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                tokio::select! {
                    result = &mut converging => panic!("slow stop returned: {result:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
                let requests = h.system.received_requests().await.unwrap();
                if requests.iter().any(|request| {
                    serde_json::from_slice::<Value>(&request.body).is_ok_and(|body| {
                        body["action"] == action
                            && body[if workspace { "projectId" } else { "threadId" }] == subject
                    })
                }) {
                    assert!(h.placement.calls().contains(&"stop tw-slow".into()));
                    break;
                }
            }
        })
        .await
        .expect("ready notification must not wait for the blocked stop");
    }
}

#[tokio::test]
async fn a_new_generation_cancels_the_previous_readiness_publication() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("ready", 200)]).await;
    let agent = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/eve/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(100)))
        .mount(&agent)
        .await;
    h.owner
        .store
        .update(THREAD, |record| Record {
            generation: Some(4),
            binding_id: Some(BINDING_4.into()),
            verify_key: Some("verify-key".into()),
            system_principal: Some(
                serde_json::from_value(json!({
                    "issuer":"https://system.example", "subject":"studio"
                }))
                .unwrap(),
            ),
            ..record
        })
        .unwrap();
    *h.placement.serving.lock().unwrap() = Some(served(BINDING_4, 4));
    h.owner
        .await_ready(THREAD, agent.address().port(), booted(THREAD), None);
    let probe = h.owner.booting[THREAD].probe.abort_handle();
    let reservation = h.owner.booting[THREAD].reservation.clone().unwrap();
    let mut newer = starting(THREAD);
    newer["generation"] = json!(5);
    assert!(!h.owner.awaiting_boot(&newer, THREAD));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !probe.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(h.sent("ready").await.is_empty());
    assert!(!reservation.current());
}

#[tokio::test]
async fn an_acknowledged_generation_keeps_its_pending_publication() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    h.owner
        .await_ready(THREAD, free_port(), booted(THREAD), None);
    let mut active = starting(THREAD);
    active["phase"] = json!("active");
    assert!(h.owner.awaiting_boot(&active, THREAD));
    assert!(h.owner.booting.contains_key(THREAD));
}

#[tokio::test]
async fn an_agent_serving_an_earlier_generations_boot_is_reported_lost_not_ready() {
    // The sandbox keeps `boot/` across restarts, and the entry consumes any ready boot
    // it finds at start, before the owner uploads this generation's. An earlier
    // unconsumed upload leaves the agent answering with a binding System has fenced.
    for workspace in [false, true] {
        let (ready, lost, subject) = if workspace {
            ("workspace_ready", "workspace_lost", "project-1")
        } else {
            ("ready", "lost", THREAD)
        };
        let mut h = Harness::thread(
            Some(Phase::Ready),
            vec![lifecycle(ready, 200), lifecycle(lost, 200)],
        )
        .await;
        let agent = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/eve/v1/health"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&agent)
            .await;
        let key = if workspace {
            workspace_key(subject)
        } else {
            THREAD.into()
        };
        let record = h.owner.store.get(THREAD).unwrap().clone();
        let principal: system_identity::Principal =
            serde_json::from_value(json!({"issuer":"https://system.example","subject":"studio"}))
                .unwrap();
        h.owner
            .store
            .put(
                &key,
                Record {
                    kind: workspace.then(|| "workspace".into()),
                    generation: Some(4),
                    binding_id: Some(BINDING_4.into()),
                    verify_key: Some("verify-key".into()),
                    system_principal: Some(principal),
                    ..record
                },
            )
            .unwrap();
        let generation = if workspace {
            Ready::Workspace {
                project: subject.into(),
                sandbox: SANDBOX.into(),
                generation: 4,
                binding: BINDING_4.into(),
                started: Instant::now(),
            }
        } else {
            booted(THREAD)
        };
        *h.placement.serving.lock().unwrap() = Some(served(BINDING_3, 3));
        h.owner
            .await_ready(&key, agent.address().port(), generation, None);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !h.owner.booting[&key].probe.is_finished() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        h.owner.settle_boots().await;

        assert!(h.sent(ready).await.is_empty(), "{ready}");
        let reports = h.sent(lost).await;
        assert_eq!(reports.len(), 1, "{lost}");
        assert_eq!(reports[0]["generation"], 4);
        assert_eq!(
            reports[0]["reason"],
            format!(
                "the agent serves binding {BINDING_3} of generation 3, not this boot's {BINDING_4}"
            )
        );
        // The unconsumed upload is cleared, so the next start waits for its own boot.
        assert_eq!(h.placement.calls(), [format!("clear boot {NAME}")]);
        assert!(!h.owner.backoff.ready(subject, Instant::now()));
        assert_eq!(
            h.owner.losses(&key),
            0,
            "a stale binding is cured, not counted"
        );
    }
}

#[tokio::test]
async fn a_starting_generation_without_a_boot_is_reported_lost_although_an_agent_answers() {
    // The boot after activation failed, or the owner process running it stopped:
    // nothing will report this generation ready, while an agent still answers.
    for workspace in [false, true] {
        let action = if workspace { "workspace_lost" } else { "lost" };
        let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle(action, 200)]).await;
        let health = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/eve/v1/health"))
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
        // The test supplies a healthy local agent directly, so no VM tunnel opens.
        h.owner.tunnels.insert(
            key.clone(),
            [tokio::spawn(async {}), tokio::spawn(async {})],
        );
        let mut env = desired("run", "starting");
        env["kind"] = json!(if workspace { "workspace" } else { "thread" });
        env["projectId"] = json!("project-1");

        let converged = h.owner.converge(&env).await;
        let lost = h.sent(action).await;
        assert_eq!(lost.len(), 1, "{action}");
        assert_eq!(lost[0]["generation"], 3);
        assert_eq!(lost[0]["reason"], "starting with no boot in progress");
        assert!(converged.is_err(), "the subject's backoff keeps growing");
        assert!(
            h.placement.calls().is_empty(),
            "recovery waits for System to mark it lost"
        );
    }
}

/// A team workspace whose generation 4 the owner activates and boots in the
/// harness's running sandbox. Returns its key and the `starting` desired state.
async fn activated_workspace(h: &mut Harness) -> (String, Value) {
    let key = standard_workspace(h);
    *h.placement.exec_unauthenticated.lock().unwrap() = false;
    std::fs::write(h.owner.config.root.join("execution.json"), b"{}").unwrap();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"workspace_activate"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "bindingId":BINDING_4,"key":concat!("test-generation-", "key-with-at-least-32-bytes"),
            "systemPrincipal":{"issuer":"https://issuer.example","subject":"system"},
            "agentPrincipal":{"issuer":"https://issuer.example","subject":"agent"}
        })))
        .mount(&h.system)
        .await;
    let env = json!({"kind":"workspace","projectId":"project-1","want":"run",
        "phase":"starting","generation":4,"sandboxId":SANDBOX,"organizationId":"org-1"});
    (key, env)
}

/// Chief's workspace is shared by every teammate and never moves to Docker: its boot
/// writes the "off" gate, and a docker request there is never read or acted on.
#[tokio::test]
async fn chiefs_workspace_never_moves_to_docker() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    activated_workspace(&mut h).await;
    h.owner
        .boot_workspace("project-1", SANDBOX, 4)
        .await
        .unwrap();
    assert_eq!(
        h.placement.docker_gates.lock().unwrap().as_slice(),
        ["tw-project1 off"]
    );

    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let key = standard_workspace(&mut h);
    *h.placement.exec_unauthenticated.lock().unwrap() = false;
    h.placement
        .docker_requests
        .lock()
        .unwrap()
        .push(uuid::Uuid::new_v4().to_string());
    h.owner.converge(&active_workspace()).await.unwrap();
    assert!(h.sent("workspace_lost").await.is_empty(), "nothing moves");
    assert!(h.owner.store.get(&key).unwrap().promotion.is_none());
    assert!(h.placement.calls().is_empty(), "{:?}", h.placement.calls());
}

/// A boot that fails, or that the gateway declines and keeps for a later pass, holds
/// no stop of the owner.
#[tokio::test]
async fn a_failed_boot_releases_the_drain() {
    for declined in [false, true] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        activated_workspace(&mut h).await;
        if declined {
            *h.placement.uploads_declined.lock().unwrap() = vec![rate_limited()];
        } else {
            *h.placement.upload_denied.lock().unwrap() = true;
        }
        assert!(
            h.owner
                .boot_workspace("project-1", SANDBOX, 4)
                .await
                .is_err()
        );
        assert_eq!(
            h.owner.refused_boots.is_empty(),
            !declined,
            "declined: {declined}"
        );
        let unfinished = h.owner.drain.finish(Duration::ZERO).await;
        assert_eq!(unfinished.boots, 0, "declined: {declined}");
    }
}

/// The gateway's rate limit on one of the boot's calls.
fn rate_limited() -> tonic::Status {
    tonic::Status::resource_exhausted("gRPC rate limit exceeded")
}

/// Access's answer when it, or Studio, did not accept the owner's token.
fn identity_not_accepted() -> tonic::Status {
    tonic::Status::internal(
        r#"HTTP 401 Unauthorized: {"error":{"code":"invalid_identity","message":"invalid_identity"}}"#,
    )
}

#[tokio::test]
async fn a_boot_the_gateway_or_access_declined_is_placed_again_for_the_same_generation() {
    // All tenants share the gateway's rate limit, and a release restarts Studio with
    // the owner. Neither answer says anything about the sandbox, whose launcher still
    // waits for that boot: losing the generation would cost a sandbox restart and
    // more gateway calls.
    for (declined, by_caller) in [(rate_limited(), true), (identity_not_accepted(), false)] {
        let mut h =
            Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
        let (key, starting) = activated_workspace(&mut h).await;
        let answer = declined.message().to_owned();
        *h.placement.uploads_declined.lock().unwrap() = vec![declined];
        let refused = h
            .owner
            .boot_workspace("project-1", SANDBOX, 4)
            .await
            .unwrap_err();
        assert_eq!(
            backoff::refused_by_caller(&refused),
            by_caller,
            "{refused:#}"
        );
        assert!(!h.owner.booting.contains_key(&key), "no readiness wait yet");

        h.owner.converge(&starting).await.unwrap();
        assert!(
            h.sent("workspace_lost").await.is_empty(),
            "the generation is kept: {answer}"
        );
        assert_eq!(
            h.sent("workspace_activate").await.len(),
            1,
            "activated once"
        );
        assert_eq!(
            h.placement.calls(),
            ["upload declined tw-project1"],
            "the sandbox is neither stopped nor started"
        );
        let uploads = h.placement.uploads.lock().unwrap().clone();
        let (ready, generation) = uploads.last().unwrap();
        assert_eq!(ready, &format!("{BOOT}/ready"), "the whole boot is placed");
        assert_eq!(generation, b"4");
        assert!(
            h.owner.awaiting_boot(&starting, "project-1"),
            "the resumed boot waits for its agent"
        );
        assert!(h.owner.refused_boots.is_empty());
    }
}

#[tokio::test]
async fn a_declined_boot_is_not_resumed_for_another_generation_or_past_the_window() {
    for expired in [false, true] {
        let mut h =
            Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
        let (key, mut starting) = activated_workspace(&mut h).await;
        *h.placement.uploads_declined.lock().unwrap() = vec![rate_limited()];
        assert!(
            h.owner
                .boot_workspace("project-1", SANDBOX, 4)
                .await
                .is_err()
        );
        if expired {
            h.owner.refused_boots.get_mut(&key).unwrap().since =
                Instant::now() - STARTUP_WINDOW - Duration::from_secs(1);
        } else {
            // System moved on: the boot this process holds is for generation 4.
            starting["generation"] = json!(5);
        }
        assert!(h.owner.converge(&starting).await.is_err());
        let lost = h.sent("workspace_lost").await;
        assert_eq!(lost.len(), 1, "expired: {expired}");
        assert_eq!(lost[0]["reason"], "starting with no boot in progress");
        assert!(h.owner.refused_boots.is_empty());
        assert!(!h.owner.booting.contains_key(&key));
    }
}

#[tokio::test]
async fn a_boot_that_failed_in_the_sandbox_is_not_kept() {
    // The gateway's own Unauthenticated can mean the sandbox's supervisor lost its
    // session, and a denial is Studio's decision: neither boot is placed again.
    for failed in [
        tonic::Status::unauthenticated("supervisor token rejected"),
        tonic::Status::permission_denied("sandbox access denied"),
    ] {
        let mut h =
            Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
        let (_, _) = activated_workspace(&mut h).await;
        *h.placement.uploads_declined.lock().unwrap() = vec![failed];
        assert!(
            h.owner
                .boot_workspace("project-1", SANDBOX, 4)
                .await
                .is_err()
        );
        assert!(h.owner.refused_boots.is_empty());
    }
}

#[tokio::test]
async fn a_boot_that_never_answers_is_replaced_but_a_refused_boot_is_not() {
    // Three passes each report a starting generation lost, then recovery runs. Only
    // a readiness wait that ran out counts toward replacing the sandbox.
    for never_answers in [true, false] {
        let mut h = Harness::thread(
            Some(Phase::Ready),
            vec![lifecycle("lost", 200), lifecycle("activate", 409)],
        )
        .await;
        for _ in 0..3 {
            if never_answers {
                let probe = tokio::spawn(async { bail!("agent did not answer") });
                h.owner.booting.insert(
                    THREAD.into(),
                    Booting {
                        probe,
                        ready: booted(THREAD),
                        reservation: None,
                    },
                );
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !h.owner.booting[THREAD].probe.is_finished() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap();
                h.owner.settle_boots().await;
            }
            // A refused boot (for example RESOURCE_EXHAUSTED) never armed a wait.
            assert!(h.owner.converge(&starting(THREAD)).await.is_err());
        }
        h.placement.calls.lock().unwrap().clear();
        let _ = h.owner.converge(&desired("run", "lost")).await;
        let expected = if never_answers {
            vec![format!("delete {NAME}"), "create tm-thread1-4".to_owned()]
        } else {
            vec![format!("stop {NAME}"), format!("start {NAME}")]
        };
        assert_eq!(
            h.placement.calls(),
            expected,
            "never answers: {never_answers}"
        );
    }
}

#[tokio::test]
async fn a_waiting_subject_is_never_booted_twice() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    h.owner
        .await_ready(THREAD, free_port(), booted(THREAD), None);
    // While System holds the generation as starting, every pass skips the subject.
    for _ in 0..3 {
        assert!(h.owner.awaiting_boot(&starting(THREAD), THREAD));
    }
    // A second wait for the same subject replaces, and ends, the first.
    let first = h.owner.booting[THREAD].probe.abort_handle();
    h.owner
        .await_ready(THREAD, free_port(), booted(THREAD), None);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !first.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the replaced wait ends");
    assert_eq!(h.owner.booting.len(), 1);
    assert!(
        h.placement.calls.lock().unwrap().is_empty(),
        "no placement call"
    );
}

#[tokio::test]
async fn ending_the_owner_ends_its_readiness_waits() {
    let h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let Harness { mut owner, .. } = h;
    owner.await_ready(THREAD, free_port(), booted(THREAD), None);
    let probe = owner.booting[THREAD].probe.abort_handle();
    drop(owner);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !probe.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the probe task ends with its owner");
}

#[tokio::test]
async fn owner_ports_near_the_top_of_the_range_fail_instead_of_overflowing() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let work = json!({"kind":"workspace","projectId":"project-2","organizationId":"org-1",
        "generation":0});
    // Workspace ports start WORKSPACE_PORT_OFFSET above the first port.
    h.owner.config.first_port = u16::MAX - WORKSPACE_PORT_OFFSET + 1;
    let error = provision_workspace_complete(&mut h, &work)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("first port"), "{error:#}");
    // Counting up from a held top port finds nothing.
    h.owner.config.first_port = u16::MAX - WORKSPACE_PORT_OFFSET;
    h.owner
        .store
        .update(THREAD, |r| Record {
            port: u16::MAX,
            ..r
        })
        .unwrap();
    let error = provision_workspace_complete(&mut h, &work)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("no free owner port"),
        "{error:#}"
    );
    assert!(h.placement.calls().is_empty(), "nothing is created");
}

/// Settles the readiness wait for `key` as soon as its probe has finished.
async fn settle_when_probed(h: &mut Harness, key: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.owner.booting[key].probe.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    h.owner.settle_boots().await;
}

#[tokio::test]
async fn commands_the_gateway_declines_are_never_a_loss() {
    // RESOURCE_EXHAUSTED is the gateway's admission limit, not the sandbox's state:
    // past the window it still neither reports the workspace lost nor counts.
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let key = standard_workspace(&mut h);
    *h.placement.exec_refused.lock().unwrap() = true;
    h.owner.exec_failing_since.insert(
        key.clone(),
        Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
    );
    h.owner.converge(&active_workspace()).await.unwrap();
    assert!(h.sent("workspace_lost").await.is_empty());
    assert_eq!(h.owner.losses(&key), 0);
}

#[tokio::test]
async fn a_probe_the_gateway_declined_waits_again_without_counting() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    // What `await_ready_after` makes of a failed probe while the tunnel is refused.
    let probe = tokio::spawn(async {
        Err(anyhow::anyhow!("agent on port 1 did not become ready")
            .context(crate::openshell::rpc::CallerRefused))
    });
    h.owner.booting.insert(
        THREAD.into(),
        Booting {
            probe,
            ready: booted(THREAD),
            reservation: None,
        },
    );
    settle_when_probed(&mut h, THREAD).await;
    assert!(h.sent("lost").await.is_empty(), "nothing was learned");
    assert_eq!(h.owner.losses(THREAD), 0);
    assert!(
        h.owner.awaiting_boot(&starting(THREAD), THREAD),
        "the generation keeps waiting after backoff"
    );
    h.owner.booting.clear();
}

#[tokio::test]
async fn a_served_binding_that_cannot_be_read_escalates_through_failing_commands() {
    // `ensure_served`'s read keeps failing inside the sandbox. Each lost generation
    // used to reboot without counting; now the read is one of the owner's commands,
    // so it waits within the window and then counts like any failing command.
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner
        .store
        .update(THREAD, |record| Record {
            generation: Some(4),
            binding_id: Some(BINDING_4.into()),
            ..record
        })
        .unwrap();
    let agent = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/eve/v1/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&agent)
        .await;
    h.owner
        .await_ready(THREAD, agent.address().port(), booted(THREAD), None);
    settle_when_probed(&mut h, THREAD).await;
    assert!(h.sent("lost").await.is_empty(), "within the window");
    assert!(h.owner.awaiting_boot(&starting(THREAD), THREAD));
    h.owner.exec_failing_since.insert(
        THREAD.into(),
        Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
    );
    h.owner.booting.get_mut(THREAD).unwrap().probe.abort();
    h.owner.booting.get_mut(THREAD).unwrap().probe = tokio::spawn(async {
        Ok(readiness::Outcome::CommandFailed(anyhow::anyhow!(
            "no current boot"
        )))
    });
    settle_when_probed(&mut h, THREAD).await;
    let lost = h.sent("lost").await;
    assert_eq!(lost.len(), 1);
    assert!(
        lost[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("sandbox commands failed beyond the startup window"),
        "{}",
        lost[0]["reason"]
    );
    assert_eq!(h.owner.losses(THREAD), 1);
    assert!(h.owner.booting.is_empty());
}

#[tokio::test]
async fn losses_counted_against_a_replaced_sandbox_do_not_replace_its_successor() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
    h.owner
        .counted_losses
        .insert(THREAD.to_owned(), ("predecessor-id".into(), 3));
    let _ = h.owner.converge(&desired("run", "lost")).await;
    assert_eq!(
        h.placement.calls(),
        [format!("stop {NAME}"), format!("start {NAME}")]
    );
}

#[tokio::test]
async fn a_failed_start_retries_the_workspaces_own_sandbox() {
    // A running workspace reboots; its start fails. Neither unanswered lookups (a gateway
    // refusal) nor one confirmed failure replaces it (`keep_workspace_tests.rs`).
    for unanswered in [true, false] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        standard_workspace(&mut h);
        *h.placement.start_fails.lock().unwrap() = true;
        *h.placement.start_fails_unanswered.lock().unwrap() = unanswered;
        let work = json!({"projectId":"project-1", "organizationId":"org-1", "generation":3});
        provision_workspace_complete(&mut h, &work).await.unwrap();
        let provisioned = complete_workspace_steps(&mut h, &work).await;
        assert!(provisioned.is_err(), "{unanswered}");
        let expected = ["stop tw-project1", "start tw-project1"];
        assert_eq!(h.placement.calls(), expected, "unanswered: {unanswered}");
    }
}

#[tokio::test]
async fn a_starting_workspace_keeps_its_runtime_when_a_driver_operation_is_pending() {
    let mut h = Harness::thread(Some(Phase::Provisioning), vec![]).await;
    let key = standard_workspace(&mut h);
    let retained = h.owner.store.get(&key).unwrap().clone();
    let result = h
        .owner
        .replaceable(
            &key,
            anyhow::anyhow!(
                "previous driver operation is still pending; retry and deletion are blocked"
            ),
        )
        .await;
    assert!(
        result.is_err(),
        "an unsettled start does not authorize replacement"
    );
    assert_eq!(h.owner.store.get(&key).unwrap(), &retained);
    assert!(h.placement.calls().is_empty());
}

#[tokio::test]
async fn a_workspace_in_an_error_that_refuses_start_is_stopped_and_started_in_place() {
    // The container exited, so the gateway refuses a start until the sandbox stops.
    let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
    standard_workspace(&mut h);
    *h.placement.error_needs_stop.lock().unwrap() = true;
    let work = json!({"projectId":"project-1", "organizationId":"org-1", "generation":3});
    provision_workspace_complete(&mut h, &work).await.unwrap();
    // This fixture refuses activation, after the sandbox is running again.
    let _ = complete_workspace_steps(&mut h, &work).await;
    assert_eq!(
        h.placement.calls(),
        ["start tw-project1", "stop tw-project1", "start tw-project1"]
    );
    assert_eq!(
        h.placement.sandboxes.lock().unwrap()["tw-project1"],
        (SANDBOX.to_owned(), Phase::Ready)
    );
    assert_eq!(
        h.owner.store.get(&workspace_key("project-1")).unwrap().name,
        "tw-project1"
    );
}

/// A source in error cannot be checked for a copy, so it is stopped and started in
/// place on its image; the image update follows when it next serves quiet, after
/// its copy is checked (Foundry, 1 Dec 2026: a copy at a start took Chief down).
#[tokio::test]
async fn a_source_in_error_behind_its_image_restarts_in_place_without_a_copy() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
    let key = standard_workspace(&mut h);
    *h.placement.error_needs_stop.lock().unwrap() = true;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.config.workspace_image_revision = Some("image-2".into());
    let work = json!({"kind":"workspace","projectId":"project-1",
        "organizationId":"org-1","generation":3});
    provision_workspace_complete(&mut h, &work).await.unwrap();
    // This fixture refuses activation, after the sandbox is running again.
    let _ = complete_workspace_steps(&mut h, &work).await;
    let current = h.owner.store.get(&key).unwrap();
    assert_eq!(current.name, "tw-project1");
    assert!(current.promotion.is_none());
    assert_eq!(current.workspace_image_revision.as_deref(), Some("image-1"));
    assert_eq!(
        h.placement.calls(),
        ["start tw-project1", "stop tw-project1", "start tw-project1"]
    );
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
    assert!(h.placement.preflight_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_blocked_workspace_stop_does_not_delay_another_workspace_recovery() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    standard_workspace(&mut h);
    let slow = active_workspace();
    let mut slow = slow;
    slow["phase"] = json!("lost");
    let mut fast = slow.clone();
    fast["projectId"] = json!("project-2");
    fast["sandboxId"] = json!("sandbox-2");
    let record = h
        .owner
        .store
        .get(&workspace_key("project-1"))
        .unwrap()
        .clone();
    h.owner
        .store
        .put(
            &workspace_key("project-2"),
            Record {
                name: "tw-project2".into(),
                sandbox_id: Some("sandbox-2".into()),
                port: free_port(),
                relay_port: Some(free_port()),
                ..record
            },
        )
        .unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert("tw-project2".into(), ("sandbox-2".into(), Phase::Ready));
    h.placement
        .stop_gates
        .lock()
        .unwrap()
        .insert("tw-project1".into(), Arc::new(tokio::sync::Notify::new()));
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let _ = h.owner.converge(&slow).await;
            let _ = h.owner.converge(&fast).await;
            if h.sent("workspace_activate")
                .await
                .iter()
                .any(|body| body["projectId"] == "project-2")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("workspace B must reach activation while workspace A still stops");
    let calls = h.placement.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| *call == "stop tw-project1")
            .count(),
        1
    );
    assert!(!calls.iter().any(|call| call == "start tw-project1"));
    assert!(calls.iter().any(|call| call == "start tw-project2"));
}

async fn complete_workspace_steps(h: &mut Harness, work: &Value) -> Result<()> {
    let key = workspace_key(text(work, "projectId")?);
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.owner.workspace_steps.contains_key(&key) {
            h.owner.advance_workspace_step(work).await?;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        Ok(())
    })
    .await
    .context("workspace placement steps did not finish")?
}

#[tokio::test]
async fn a_changed_workspace_waits_for_its_inflight_stop_and_cannot_boot_the_old_generation() {
    for changed in ["generation", "binding", "authority", "sandbox", "want"] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let key = standard_workspace(&mut h);
        let mut work = active_workspace();
        work["phase"] = json!("lost");
        let gate = Arc::new(tokio::sync::Notify::new());
        h.placement
            .stop_gates
            .lock()
            .unwrap()
            .insert("tw-project1".into(), gate.clone());
        h.owner.converge(&work).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !h
                .placement
                .calls()
                .iter()
                .any(|call| call == "stop tw-project1")
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        match changed {
            "generation" => work["generation"] = json!(4),
            "want" => {
                work["want"] = json!("stop");
                work["phase"] = json!("stopping");
            }
            _ => h
                .owner
                .store
                .update(&key, |mut record| {
                    match changed {
                        "binding" => record.binding_id = Some(BINDING_4.into()),
                        "authority" => {
                            record.authority.as_mut().unwrap().organization = "different".into()
                        }
                        "sandbox" => record.sandbox_id = Some("successor".into()),
                        _ => unreachable!(),
                    }
                    record
                })
                .unwrap(),
        }
        for _ in 0..3 {
            h.owner.converge(&work).await.unwrap();
            assert!(h.owner.workspace_steps.contains_key(&key), "{changed}");
        }
        assert_eq!(h.placement.calls(), ["stop tw-project1"], "{changed}");
        gate.notify_one();
        complete_workspace_steps(&mut h, &work).await.unwrap();
        assert_eq!(h.placement.calls(), ["stop tw-project1"], "{changed}");
        assert!(h.sent("workspace_activate").await.is_empty());
    }
}

#[tokio::test]
async fn workspace_stop_keeps_the_acknowledged_transition_and_reports_missing_sandboxes() {
    for missing in [false, true] {
        let mut h = Harness::thread(
            Some(Phase::Ready),
            vec![
                lifecycle("workspace_acknowledge", 200),
                lifecycle("workspace_stopped", 200),
            ],
        )
        .await;
        let key = standard_workspace(&mut h);
        let mut work = active_workspace();
        work["want"] = json!("stop");
        work["phase"] = json!("idle");
        let gate = Arc::new(tokio::sync::Notify::new());
        h.placement
            .stop_gates
            .lock()
            .unwrap()
            .insert("tw-project1".into(), gate.clone());
        h.owner.converge(&work).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while h.placement.calls().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        work["phase"] = json!("stopping");
        h.owner.converge(&work).await.unwrap();
        assert!(h.owner.workspace_steps.contains_key(&key));
        if missing {
            h.placement.sandboxes.lock().unwrap().remove("tw-project1");
        }
        gate.notify_one();
        complete_workspace_steps(&mut h, &work).await.unwrap();
        assert_eq!(h.sent("workspace_acknowledge").await.len(), 1);
        assert_eq!(h.sent("workspace_stopped").await.len(), 1);
        assert_eq!(h.placement.calls(), ["stop tw-project1"]);
    }
}

#[tokio::test]
async fn a_rate_limited_workspace_stop_retries_without_counting_or_replacing() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = standard_workspace(&mut h);
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    *h.placement.stop_refused.lock().unwrap() = true;
    h.owner.converge(&work).await.unwrap();
    let error = complete_workspace_steps(&mut h, &work).await.unwrap_err();
    assert!(backoff::refused_by_caller(&error));
    h.owner.settled(
        "project-1",
        &work["want"],
        &work["phase"],
        &work["generation"],
        Err(error),
    );
    assert!(!h.owner.backoff.ready("project-1", Instant::now()));
    assert_eq!(h.owner.losses(&key), 0);
    assert_eq!(h.placement.calls(), ["stop tw-project1"]);
    assert!(h.sent("workspace_lost").await.is_empty());
    *h.placement.stop_refused.lock().unwrap() = false;
    h.owner.backoff.succeeded("project-1");
    h.owner.converge(&work).await.unwrap();
    assert!(
        complete_workspace_steps(&mut h, &work).await.is_err(),
        "fixture stops at activation"
    );
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1", "stop tw-project1", "start tw-project1"]
    );
}

#[tokio::test]
async fn a_changed_generation_cannot_activate_after_its_inflight_start() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    let key = standard_workspace(&mut h);
    let mut work = active_workspace();
    work["phase"] = json!("suspended");
    let gate = Arc::new(tokio::sync::Notify::new());
    h.placement
        .start_gates
        .lock()
        .unwrap()
        .insert("tw-project1".into(), gate.clone());
    h.owner.converge(&work).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !h
            .placement
            .calls()
            .iter()
            .any(|call| call == "start tw-project1")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    work["generation"] = json!(4);
    h.owner.converge(&work).await.unwrap();
    assert!(h.owner.workspace_steps.contains_key(&key));
    gate.notify_one();
    complete_workspace_steps(&mut h, &work).await.unwrap();
    assert_eq!(h.placement.calls(), ["start tw-project1"]);
    assert!(h.sent("workspace_activate").await.is_empty());
    assert_eq!(h.owner.store.get(&key).unwrap().generation, Some(3));
}

#[tokio::test]
async fn prior_allocation_cleanup_requires_confirmed_absence() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.pending_deletion = Some(state::PendingDeletion {
                name: "tm-thread1-old".into(),
                sandbox_id: "old-sandbox".into(),
                request_id: "original-cleanup".into(),
                acknowledged: true,
                retires: false,
            });
            record
        })
        .unwrap();
    h.placement.sandboxes.lock().unwrap().insert(
        "tm-thread1-old".into(),
        ("old-sandbox".into(), Phase::Deleting),
    );
    assert!(h.owner.reconcile_prior_cleanup(THREAD).await.is_err());
    assert!(
        h.owner
            .store
            .get(THREAD)
            .unwrap()
            .pending_deletion
            .is_some()
    );
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .remove("tm-thread1-old");
    *h.placement.unreachable.lock().unwrap() = true;
    assert!(h.owner.reconcile_prior_cleanup(THREAD).await.is_err());
    assert!(
        h.owner
            .store
            .get(THREAD)
            .unwrap()
            .pending_deletion
            .is_some()
    );
    *h.placement.unreachable.lock().unwrap() = false;
    h.owner.reconcile_prior_cleanup(THREAD).await.unwrap();
    let record = h.owner.store.get(THREAD).unwrap();
    assert!(record.pending_deletion.is_none());
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    assert!(
        h.placement.calls().is_empty(),
        "must not delete the current allocation"
    );
}

async fn finish_retained_cleanup(h: &mut Harness, env: &Value) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while h
            .owner
            .retained_cleanup
            .as_ref()
            .is_some_and(|pending| !pending.task.is_finished())
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    h.owner.reconcile_replaced_workspace_compute(env).await;
}

#[tokio::test]
async fn thirty_nine_retained_workspaces_are_paced_and_do_not_delay_startup() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = standard_workspace(&mut h);
    let current = h.owner.store.get(&key).unwrap().clone();
    let mut old = Vec::new();
    for index in 0..39 {
        let name = format!("tw-retained-{index}");
        let id = format!("retained-{index}");
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(name.clone(), (id.clone(), Phase::Stopped));
        old.push(
            serde_json::to_value(Record {
                name,
                sandbox_id: Some(id),
                ..current.clone()
            })
            .unwrap(),
        );
    }
    h.owner
        .store
        .update(&key, |record| Record {
            replaced: old,
            ..record
        })
        .unwrap();
    let env = active_workspace();
    h.owner.config.retain_replaced_workspaces = true;
    h.owner.delete_replaced(&key).await;
    assert!(
        h.placement.calls().is_empty(),
        "readiness must not rescan retained allocations"
    );
    h.owner.reconcile_replaced_workspace_compute(&env).await;
    finish_retained_cleanup(&mut h, &env).await;
    let count = h.placement.sandbox_authorities.lock().unwrap().len();
    for _ in 0..20 {
        h.owner.reconcile_replaced_workspace_compute(&env).await;
    }
    assert_eq!(
        h.placement.sandbox_authorities.lock().unwrap().len(),
        count,
        "the global interval caps historical calls"
    );
    let mut wake = env.clone();
    wake["phase"] = json!("suspended");
    h.owner.converge(&wake).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !h.placement.calls().contains(&"start tw-project1".into()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("historical cleanup must not delay Chief wake");
    for _ in 1..39 {
        h.owner.next_retained_cleanup = Instant::now();
        h.owner.reconcile_replaced_workspace_compute(&env).await;
        finish_retained_cleanup(&mut h, &env).await;
    }
    let count = h.placement.sandbox_authorities.lock().unwrap().len();
    h.owner
        .store
        .update(&key, |record| Record {
            generation: Some(12),
            ..record
        })
        .unwrap();
    h.owner.next_retained_cleanup = Instant::now();
    h.owner.reconcile_replaced_workspace_compute(&env).await;
    assert_eq!(
        h.placement.sandbox_authorities.lock().unwrap().len(),
        count,
        "a generation change must not rescan stopped predecessors"
    );
    assert_eq!(h.owner.retained_checks.len(), 39);
    let report = h
        .owner
        .capacity
        .report(Instant::now(), &h.owner.store.records);
    assert_eq!(report["paused"].as_array().unwrap().len(), 39);
    // A later observed restart is stopped by the periodic revalidation.
    for until in h.owner.retained_checks.values_mut() {
        *until = Instant::now();
    }
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .get_mut("tw-retained-0")
        .unwrap()
        .1 = Phase::Ready;
    h.owner.next_retained_cleanup = Instant::now();
    h.owner.reconcile_replaced_workspace_compute(&env).await;
    finish_retained_cleanup(&mut h, &env).await;
    assert!(h.placement.calls().contains(&"stop tw-retained-0".into()));
}

fn retained_workspace_predecessor(h: &mut Harness) -> String {
    let key = standard_workspace(h);
    let old = h.owner.store.get(&key).unwrap().clone();
    h.owner
        .store
        .put(
            &key,
            Record {
                name: "tw-project1-4".into(),
                sandbox_id: None,
                creation_request_id: Some(uuid::Uuid::new_v4().to_string()),
                replaced: vec![serde_json::to_value(old.clone()).unwrap()],
                ..old
            },
        )
        .unwrap();
    key
}

#[tokio::test]
async fn failed_workspace_successor_releases_predecessor_compute_but_keeps_storage() {
    for retain in [false, true] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        h.owner.config.retain_replaced_workspaces = retain;
        let key = retained_workspace_predecessor(&mut h);
        *h.placement.create_refused.lock().unwrap() = true;
        let mut env = active_workspace();
        env["phase"] = json!("lost");
        assert!(h.owner.converge(&env).await.is_err());
        assert_eq!(
            h.placement.sandboxes.lock().unwrap().get("tw-project1"),
            Some(&(SANDBOX.into(), Phase::Stopped)),
            "retain policy: {retain}"
        );
        assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
        assert_eq!(
            h.placement.calls(),
            ["stop tw-project1", "create tw-project1-4"]
        );
        assert!(
            !h.placement
                .calls()
                .iter()
                .any(|call| call.starts_with("delete "))
        );
        // Reconciliation must not issue another stop once the provider confirms it.
        assert!(h.owner.converge(&env).await.is_err());
        assert_eq!(
            h.placement
                .calls()
                .iter()
                .filter(|call| call.starts_with("stop "))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn workspace_predecessor_stop_failure_blocks_new_allocation_without_deleting_storage() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    *h.placement.stop_refused.lock().unwrap() = true;
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    assert!(h.owner.converge(&env).await.is_err());
    assert_eq!(h.placement.calls(), ["stop tw-project1"]);
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1"),
        Some(&(SANDBOX.into(), Phase::Ready))
    );
    *h.placement.stop_refused.lock().unwrap() = false;
    *h.placement.create_refused.lock().unwrap() = true;
    assert!(h.owner.converge(&env).await.is_err());
    assert_eq!(
        h.placement.calls(),
        [
            "stop tw-project1",
            "stop tw-project1",
            "create tw-project1-4"
        ]
    );
}

#[tokio::test]
async fn absent_workspace_predecessor_with_successor_name_does_not_block_create() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    // The retired allocation is gone, but its name is the pending successor's
    // name too. A name-only guard before provider lookup incorrectly blocks it.
    h.owner
        .store
        .update(&key, |record| Record {
            name: "tw-project1".into(),
            ..record
        })
        .unwrap();
    h.placement.sandboxes.lock().unwrap().remove("tw-project1");
    *h.placement.create_refused.lock().unwrap() = true;
    let mut env = active_workspace();
    env["phase"] = json!("requested");
    env["sandboxId"] = Value::Null;

    assert!(h.owner.converge(&env).await.is_err());
    assert_eq!(
        h.placement.calls(),
        ["create tw-project1"],
        "confirmed absence must allow an independent successor admission"
    );
    assert!(
        h.placement
            .sandbox_authorities
            .lock()
            .unwrap()
            .iter()
            .any(|(name, _)| name == "tw-project1"),
        "the retired name must be looked up before applying current-source protection"
    );
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
}

#[tokio::test]
async fn retained_workspace_cleanup_never_stops_its_live_authoritative_source() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    h.owner
        .store
        .update(&key, |record| Record {
            name: "tw-project1".into(),
            sandbox_id: Some(SANDBOX.into()),
            ..record
        })
        .unwrap();
    let mut env = active_workspace();
    env["phase"] = json!("lost");

    assert!(h.owner.converge(&env).await.is_err());
    assert!(
        h.placement.calls().is_empty(),
        "the live authoritative source must not be stopped or replaced"
    );
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1"),
        Some(&(SANDBOX.into(), Phase::Ready))
    );
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
}

#[tokio::test]
async fn reused_workspace_predecessor_name_does_not_block_independent_successor() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    h.placement.sandboxes.lock().unwrap().insert(
        "tw-project1".into(),
        ("reused-occupant".into(), Phase::Ready),
    );
    *h.placement.create_refused.lock().unwrap() = true;
    let mut env = active_workspace();
    env["phase"] = json!("lost");

    assert!(h.owner.converge(&env).await.is_err());
    assert_eq!(
        h.placement.calls(),
        ["create tw-project1-4"],
        "a different-ID occupant proves the retired allocation absent without stopping its replacement"
    );
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1"),
        Some(&("reused-occupant".into(), Phase::Ready))
    );
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
}

#[tokio::test]
async fn denied_workspace_predecessor_stop_does_not_skip_later_predecessors() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    h.owner
        .store
        .update(&key, |mut record| {
            let mut second: Record = serde_json::from_value(record.replaced[0].clone()).unwrap();
            second.name = "tw-project1-2".into();
            second.sandbox_id = Some("predecessor-2".into());
            record.replaced.push(serde_json::to_value(second).unwrap());
            record
        })
        .unwrap();
    h.placement.sandboxes.lock().unwrap().insert(
        "tw-project1-2".into(),
        ("predecessor-2".into(), Phase::Ready),
    );
    h.placement
        .stop_denied_names
        .lock()
        .unwrap()
        .insert("tw-project1".into());
    let mut env = active_workspace();
    env["phase"] = json!("lost");

    h.owner.reconcile_replaced_workspace_compute(&env).await;
    finish_retained_cleanup(&mut h, &env).await;
    h.owner.next_retained_cleanup = Instant::now();
    h.owner.reconcile_replaced_workspace_compute(&env).await;
    finish_retained_cleanup(&mut h, &env).await;
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1", "stop tw-project1-2"],
        "a denied predecessor must not skip later background cleanup"
    );
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1"),
        Some(&(SANDBOX.into(), Phase::Ready))
    );
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1-2"),
        Some(&("predecessor-2".into(), Phase::Stopped))
    );
    let record = h.owner.store.get(&key).unwrap();
    assert_eq!(record.replaced.len(), 2);
    assert!(record.sandbox_id.is_none());
}

fn retained_cleanup_key(record: &Record) -> String {
    let bytes = serde_json::to_vec(&(
        &record.name,
        record.sandbox_id.as_ref().unwrap(),
        record.authority.as_ref().unwrap(),
    ))
    .unwrap();
    format!(
        "retained:{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(bytes)
    )
}

fn two_retained_workspace_predecessors(h: &mut Harness) -> (String, String) {
    let key = retained_workspace_predecessor(h);
    let first: Record =
        serde_json::from_value(h.owner.store.get(&key).unwrap().replaced[0].clone()).unwrap();
    let second = Record {
        name: "tw-project1-2".into(),
        sandbox_id: Some("predecessor-2".into()),
        ..first.clone()
    };
    h.owner
        .store
        .update(&key, |mut record| {
            record.replaced.push(serde_json::to_value(&second).unwrap());
            record
        })
        .unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert(second.name.clone(), ("predecessor-2".into(), Phase::Ready));
    h.placement
        .stop_denied_names
        .lock()
        .unwrap()
        .insert(first.name.clone());
    (key, retained_cleanup_key(&second))
}

#[tokio::test]
async fn transient_retained_predecessor_retries_after_unrelated_permission_denial() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let (key, second_check) = two_retained_workspace_predecessors(&mut h);
    h.owner
        .store
        .update(&key, |record| Record {
            sandbox_id: Some("successor-4".into()),
            ..record
        })
        .unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert("tw-project1-4".into(), ("successor-4".into(), Phase::Ready));
    h.placement
        .stop_unavailable_once
        .lock()
        .unwrap()
        .insert("tw-project1-2".into());
    let mut env = active_workspace();
    env["sandboxId"] = json!("successor-4");

    for _ in 0..2 {
        h.owner.next_retained_cleanup = Instant::now();
        assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
        finish_retained_cleanup(&mut h, &env).await;
    }
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1", "stop tw-project1-2"]
    );
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1-2"),
        Some(&("predecessor-2".into(), Phase::Ready)),
        "Unavailable must leave the second predecessor pending"
    );
    h.owner.backoff.elapse(&second_check);
    h.owner.next_retained_cleanup = Instant::now();
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    finish_retained_cleanup(&mut h, &env).await;
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1-2"),
        Some(&("predecessor-2".into(), Phase::Stopped)),
        "the next eligible pass must retry B independently of A"
    );
    assert_eq!(
        h.placement.calls(),
        [
            "stop tw-project1",
            "stop tw-project1-2",
            "stop tw-project1-2"
        ],
        "B must retry successfully without retrying unrelated denied A"
    );
    let lookups = h.placement.sandbox_authorities.lock().unwrap();
    assert_eq!(
        lookups
            .iter()
            .filter(|(name, _)| name == "tw-project1")
            .count(),
        1
    );
    assert_eq!(
        lookups
            .iter()
            .filter(|(name, _)| name == "tw-project1-2")
            .count(),
        2
    );
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-project1-4"),
        Some(&("successor-4".into(), Phase::Ready))
    );
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 2);
}

#[tokio::test]
async fn workspace_predecessor_stop_reconciles_while_successor_is_parked() {
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![lifecycle("workspace_start_status", 200)],
    )
    .await;
    let key = retained_workspace_predecessor(&mut h);
    h.owner
        .store
        .update(&key, |record| Record {
            sandbox_id: Some("authoritative-source-4".into()),
            promotion: Some(state::Promotion {
                target_name: "tw-project1-5".into(),
                target_id: None,
                generation: 4,
                requests: vec![],
                workspace_image_revision: Some("new-image".into()),
                create: None,
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            }),
            ..record
        })
        .unwrap();
    h.placement.sandboxes.lock().unwrap().insert(
        "tw-project1-4".into(),
        ("authoritative-source-4".into(), Phase::Ready),
    );
    h.owner.config.retain_replaced_workspaces = true;
    h.owner.backoff.park("project-1", "\"run\":\"lost\":3");
    *h.placement.stop_refused.lock().unwrap() = true;
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"environments":[env]})))
        .mount(&h.system)
        .await;
    let Harness {
        owner,
        placement,
        system: _system,
        _identity,
        _root,
    } = h;
    let task = tokio::spawn(owner.run());
    tokio::time::sleep(Duration::from_millis(800)).await;
    *placement.stop_refused.lock().unwrap() = false;
    tokio::time::sleep(Duration::from_millis(4800)).await;
    task.abort();
    let _ = task.await;
    assert_eq!(
        placement.sandboxes.lock().unwrap().get("tw-project1"),
        Some(&(SANDBOX.into(), Phase::Stopped))
    );
    assert_eq!(placement.calls(), ["stop tw-project1", "stop tw-project1"]);
    assert_eq!(
        placement.sandboxes.lock().unwrap().get("tw-project1-4"),
        Some(&("authoritative-source-4".into(), Phase::Ready)),
        "an uncommitted transfer's authoritative source must remain available"
    );
    assert!(
        start_statuses(&_system).await.is_empty(),
        "historical cleanup must not fail the current workspace"
    );
    let saved: BTreeMap<String, Record> =
        serde_json::from_slice(&std::fs::read(_root.path().join("owner-state.json")).unwrap())
            .unwrap();
    assert_eq!(saved[&key].replaced.len(), 1);
}

#[tokio::test]
async fn held_predecessor_stop_does_not_block_unrelated_readiness_settlement() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_ready", 200)]).await;
    let key = retained_workspace_predecessor(&mut h);
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.placement.stop_gate.lock().unwrap() = Some(gate);
    let other = workspace_key("project-2");
    let record = h.owner.store.get(&key).unwrap().clone();
    h.owner
        .store
        .put(
            &other,
            Record {
                name: "tw-project2".into(),
                sandbox_id: Some("sandbox-2".into()),
                replaced: vec![],
                ..record
            },
        )
        .unwrap();
    let http = h.owner.http.clone();
    let identity = h.owner.config.identity.clone();
    let url = h.system.uri();
    let probe = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        readiness::api(
            &http,
            &identity,
            &url,
            json!({
                "action":"workspace_ready", "projectId":"project-2", "generation":3,
            }),
        )
        .await?;
        Ok(readiness::Outcome::Published(Duration::from_millis(250)))
    });
    h.owner.booting.insert(
        other,
        Booting {
            probe,
            reservation: None,
            ready: Ready::Workspace {
                project: "project-2".into(),
                sandbox: "sandbox-2".into(),
                generation: 3,
                binding: "binding-3".into(),
                started: Instant::now(),
            },
        },
    );
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"environments":[env]})))
        .mount(&h.system)
        .await;
    let Harness {
        owner,
        placement,
        system,
        _identity,
        _root,
    } = h;
    let task = tokio::spawn(owner.run());
    tokio::time::sleep(Duration::from_millis(800)).await;
    task.abort();
    let _ = task.await;
    assert_eq!(placement.calls(), ["stop tw-project1"]);
    let journal = std::fs::read_to_string(_root.path().join("owner-journal.jsonl")).unwrap();
    assert!(
        journal
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|event| event["event"] == "workspace_ready" && event["projectId"] == "project-2"),
        "a held predecessor RPC must not stall another workspace's ready settlement"
    );
    let requests = system.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .filter(|request| request.method.as_str() == "POST" && request.url.path() == LIFECYCLE)
            .any(|request| {
                serde_json::from_slice::<Value>(&request.body).unwrap()["action"]
                    == "workspace_ready"
            })
    );
}

#[tokio::test]
async fn emptied_retained_records_retire_an_inflight_stop_without_suppressing_convergence() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    *h.placement.stop_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Notify::new()));
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    assert!(h.owner.retained_cleanup.is_some());
    // A predecessor whose files its successor holds goes once the successor serves.
    h.owner
        .store
        .update(&key, |record| Record {
            replaced: record
                .replaced
                .into_iter()
                .map(|mut old| {
                    super::cleanup::mark_copied(&mut old);
                    old
                })
                .collect(),
            ..record
        })
        .unwrap();
    h.owner.delete_replaced(&key).await;
    assert!(h.owner.store.get(&key).unwrap().replaced.is_empty());
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    assert!(
        h.owner.retained_cleanup.is_none(),
        "ready cleanup must retire its orphaned task"
    );
    *h.placement.create_refused.lock().unwrap() = true;
    assert!(h.owner.converge(&env).await.is_err());
    assert!(!h.owner.replaced_stops.contains_key(&key));
}

#[tokio::test]
async fn retained_workspace_cleanup_adopts_legacy_authority_before_provider_calls() {
    for explicit in [false, true] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let key = retained_workspace_predecessor(&mut h);
        let prior_authority = Authority {
            actor: "retained-actor".into(),
            organization: "retained-org".into(),
            conversation: "retained-conversation".into(),
            runtime: crate::openshell::runtime::Runtime::Standard,
            size: Default::default(),
        };
        h.owner
            .store
            .update(&key, |mut record| {
                record.authority = None;
                let mut prior: Record = serde_json::from_value(record.replaced[0].clone()).unwrap();
                prior.authority = explicit.then(|| prior_authority.clone());
                record.replaced[0] = serde_json::to_value(prior).unwrap();
                record
            })
            .unwrap();
        let mut env = active_workspace();
        env["phase"] = json!("lost");
        assert!(
            h.owner.reconcile_replaced_workspace_compute(&env).await,
            "legacy authority adoption must precede the retained cleanup gate"
        );
        finish_retained_cleanup(&mut h, &env).await;
        let adopted =
            workspace_authority(&env, crate::openshell::runtime::Runtime::Docker).unwrap();
        assert_eq!(
            h.owner.store.get(&key).unwrap().authority.as_ref(),
            Some(&adopted)
        );
        let expected = if explicit { &prior_authority } else { &adopted };
        let lookups = h.placement.sandbox_authorities.lock().unwrap();
        assert_eq!(
            &lookups
                .iter()
                .find(|(name, _)| name == "tw-project1")
                .unwrap()
                .1,
            expected
        );
        assert_eq!(
            h.placement.sandboxes.lock().unwrap().get("tw-project1"),
            Some(&(SANDBOX.into(), Phase::Stopped))
        );
    }
}

#[tokio::test]
async fn historical_cleanup_failure_does_not_change_workspace_start_status() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    retained_workspace_predecessor(&mut h);
    *h.placement.stop_refused.lock().unwrap() = true;
    let env = active_workspace();
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    finish_retained_cleanup(&mut h, &env).await;
    assert!(h.sent("workspace_start_status").await.is_empty());
    assert!(h.owner.retained_checks.is_empty());
}

#[tokio::test]
async fn changed_retained_predecessors_cannot_reuse_a_cached_stop_confirmation() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    finish_retained_cleanup(&mut h, &env).await;
    h.owner
        .store
        .update(&key, |mut record| {
            let mut old: Record = serde_json::from_value(record.replaced[0].clone()).unwrap();
            old.name = "tw-older".into();
            old.sandbox_id = Some("older-2".into());
            record.replaced.push(serde_json::to_value(old).unwrap());
            record
        })
        .unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert("tw-older".into(), ("older-2".into(), Phase::Ready));
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.placement.stop_gate.lock().unwrap() = Some(gate.clone());
    *h.placement.create_refused.lock().unwrap() = true;
    h.owner.converge(&env).await.unwrap();
    assert_eq!(h.placement.calls(), ["stop tw-project1", "stop tw-older"]);
    assert_eq!(
        h.placement.sandboxes.lock().unwrap().get("tw-older"),
        Some(&("older-2".into(), Phase::Ready))
    );
    gate.notify_one();
    tokio::task::yield_now().await;
    assert!(h.owner.stop_replaced_workspace_compute(&key).await.unwrap());
    assert_eq!(
        h.owner.retained_checks.len(),
        2,
        "each stopped allocation keeps its own confirmation"
    );
    assert!(h.owner.converge(&env).await.is_err());
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1", "stop tw-older", "create tw-project1-4"]
    );
}

#[tokio::test]
async fn changed_authoritative_source_cannot_reuse_a_retained_stop_confirmation() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    finish_retained_cleanup(&mut h, &env).await;
    h.owner
        .store
        .update(&key, |record| Record {
            name: "tw-project1".into(),
            sandbox_id: Some(SANDBOX.into()),
            promotion: Some(state::Promotion {
                target_name: "tw-project1-5".into(),
                target_id: None,
                generation: 4,
                requests: vec![],
                workspace_image_revision: Some("next-image".into()),
                create: None,
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            }),
            ..record
        })
        .unwrap();
    let error = h
        .owner
        .stop_replaced_workspace_compute(&key)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("still the current workspace"));
    assert_eq!(
        h.placement.calls(),
        ["stop tw-project1"],
        "changed source protection must be checked without stopping the current source"
    );
    h.owner
        .store
        .update(&key, |mut record| {
            record.replaced.clear();
            record
        })
        .unwrap();
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
}

#[path = "promotion_retry_tests.rs"]
mod promotion_retry_tests;

#[path = "delivery/docker_move_tests.rs"]
mod docker_move_tests;

#[path = "replaced_release_tests.rs"]
mod replaced_release_tests;

#[path = "parked_report_tests.rs"]
mod parked_report_tests;

#[path = "delivery/stopping_tests.rs"]
mod stopping_tests;

#[path = "delivery/start_wait_tests.rs"]
mod start_wait_tests;

#[path = "delivery/preparation_tests.rs"]
mod preparation_tests;

#[path = "tunnel_port_tests.rs"]
mod tunnel_port_tests;

#[tokio::test]
async fn capability_preflight_rejection_preserves_source_without_fencing() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime =
                crate::openshell::runtime::Runtime::Standard;
            record
        })
        .unwrap();
    h.placement
        .docker_requests
        .lock()
        .unwrap()
        .push("request-docker".into());
    *h.placement.preflight_fails.lock().unwrap() = true;
    let before = h.owner.store.get(THREAD).unwrap().clone();
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    assert_eq!(h.owner.store.get(THREAD).unwrap(), &before);
    assert!(h.sent("lost").await.is_empty());
    assert!(h.placement.calls().is_empty());
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
    assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    assert_eq!(
        h.placement.sandboxes.lock().unwrap()[NAME],
        (SANDBOX.into(), Phase::Ready)
    );
    assert_eq!(
        h.placement.preflight_requests.lock().unwrap().as_slice(),
        [(before.authority.unwrap(), NAME.into(), SANDBOX.into())]
    );
}

#[tokio::test]
async fn image_preflight_rejection_preserves_source_without_fencing() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = standard_workspace(&mut h);
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.config.workspace_image_revision = Some("image-2".into());
    *h.placement.preflight_fails.lock().unwrap() = true;
    let before = h.owner.store.get(&key).unwrap().clone();
    assert!(!h.owner.observe(&key, 3, Some(300), None).await);
    let after = h.owner.store.get(&key).unwrap().clone();
    // The failed check holds the update instead of exporting again at every check.
    assert!(after.image_update_held.is_some());
    assert_eq!(
        Record {
            image_update_held: None,
            ..after
        },
        before
    );
    assert!(h.system.received_requests().await.unwrap().is_empty());
    assert!(h.placement.calls().is_empty());
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
    assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    assert_eq!(
        h.placement.sandboxes.lock().unwrap()[&before.name],
        (SANDBOX.into(), Phase::Ready)
    );
    assert_eq!(
        h.placement.preflight_requests.lock().unwrap().as_slice(),
        [(before.authority.unwrap(), before.name, SANDBOX.into())]
    );
}

fn changed_image_docker_workspace(h: &mut Harness) -> String {
    let key = standard_workspace(h);
    h.owner
        .store
        .update(&key, |mut record| {
            record.authority.as_mut().unwrap().runtime = crate::openshell::runtime::Runtime::Docker;
            record.workspace_image_revision = Some("image-1".into());
            record
        })
        .unwrap();
    h.owner.config.workspace_image_revision = Some("image-2".into());
    key
}

#[tokio::test]
async fn changed_image_absent_docker_workspace_reports_loss_and_replaces_normally() {
    let mut h = Harness::thread(
        None,
        vec![
            lifecycle("workspace_lost", 200),
            lifecycle("workspace_activate", 409),
        ],
    )
    .await;
    let key = changed_image_docker_workspace(&mut h);
    h.owner.converge(&active_workspace()).await.unwrap();
    let lost = h.sent("workspace_lost").await;
    assert_eq!(
        lost.len(),
        1,
        "absence must reach ordinary lifecycle recovery"
    );
    assert_eq!(lost[0]["projectId"], "project-1");
    assert_eq!(lost[0]["generation"], 3);
    assert!(h.placement.preflight_requests.lock().unwrap().is_empty());
    assert!(h.placement.calls().is_empty());

    let mut work = active_workspace();
    work["phase"] = json!("lost");
    assert!(
        h.owner.converge(&work).await.is_err(),
        "the replacement stops at the fixture's activation refusal"
    );
    assert_eq!(h.placement.calls(), ["create tw-project1-4"]);
    assert_eq!(h.sent("workspace_activate").await.len(), 1);
    let replacement = h.owner.store.get(&key).unwrap();
    assert_eq!(replacement.name, "tw-project1-4");
    assert_eq!(replacement.sandbox_id.as_deref(), Some("tw-project1-4-id"));
    assert_eq!(
        replacement.workspace_image_revision.as_deref(),
        Some("image-2")
    );
    assert_eq!(
        replacement.authority.as_ref().unwrap().runtime,
        crate::openshell::runtime::Runtime::Docker
    );
    assert!(replacement.promotion.is_none());
    assert!(h.placement.preflight_requests.lock().unwrap().is_empty());
    assert!(h.placement.delete_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn changed_image_stopped_or_deleting_workspace_reports_lifecycle_loss() {
    for phase in [Phase::Stopped, Phase::Deleting] {
        let mut h = Harness::thread(Some(phase), vec![lifecycle("workspace_lost", 200)]).await;
        let key = changed_image_docker_workspace(&mut h);
        *h.placement.preflight_fails.lock().unwrap() = true;
        let before = h.owner.store.get(&key).unwrap().clone();
        h.owner.converge(&active_workspace()).await.unwrap();
        assert_eq!(h.sent("workspace_lost").await.len(), 1, "{phase:?}");
        assert_eq!(h.owner.store.get(&key).unwrap(), &before);
        assert_eq!(h.owner.losses(&key), 0);
        assert!(h.placement.preflight_requests.lock().unwrap().is_empty());
        assert!(h.placement.calls().is_empty());
    }
}

#[tokio::test]
async fn changed_image_failed_workspace_keeps_its_lifecycle_window() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![lifecycle("workspace_lost", 200)]).await;
    let key = changed_image_docker_workspace(&mut h);
    *h.placement.preflight_fails.lock().unwrap() = true;
    h.owner.converge(&active_workspace()).await.unwrap();
    assert!(h.sent("workspace_lost").await.is_empty());
    assert!(h.owner.starting_since.contains_key(&key));
    assert_eq!(h.owner.losses(&key), 0);

    h.owner.starting_since.insert(
        key.clone(),
        Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
    );
    h.owner.next_check.remove(&key);
    h.owner.converge(&active_workspace()).await.unwrap();
    assert_eq!(h.sent("workspace_lost").await.len(), 1);
    assert_eq!(h.owner.losses(&key), 1);
    assert!(h.placement.preflight_requests.lock().unwrap().is_empty());
    assert!(h.placement.calls().is_empty());
}

#[tokio::test]
async fn capability_non_ready_sources_reach_lifecycle_recovery_before_preflight() {
    for pending in [false, true] {
        for phase in [
            None,
            Some(Phase::Stopped),
            Some(Phase::Deleting),
            Some(Phase::Failed),
        ] {
            let mut h = Harness::thread(phase, vec![lifecycle("lost", 200)]).await;
            let mut source = h.owner.store.get(THREAD).unwrap().clone();
            source.authority.as_mut().unwrap().runtime =
                crate::openshell::runtime::Runtime::Standard;
            if pending {
                let create = h
                    .owner
                    .promotion_create(
                        &source,
                        &desired("run", "active"),
                        false,
                        "tm-thread1-4",
                        false,
                    )
                    .unwrap();
                source.promotion = Some(state::Promotion {
                    target_name: "tm-thread1-4".into(),
                    target_id: None,
                    generation: 4,
                    requests: vec!["request-docker".into()],
                    workspace_image_revision: None,
                    create: Some(create),
                    size: None,
                    step_up: false,
                    admission_started: None,
                    refused_targets: Vec::new(),
                    identity: None,
                    refused_creates: 0,
                    unready_sources: 0,
                    trigger: None,
                    capacity_wait: None,
                });
            }
            h.owner.store.put(THREAD, source.clone()).unwrap();
            h.placement
                .docker_requests
                .lock()
                .unwrap()
                .push("request-docker".into());
            *h.placement.preflight_fails.lock().unwrap() = true;
            h.owner.converge(&desired("run", "active")).await.unwrap();
            if phase == Some(Phase::Failed) {
                assert!(h.sent("lost").await.is_empty());
                assert!(h.owner.starting_since.contains_key(THREAD));
                expire_window(&mut h);
                h.owner.next_check.remove(THREAD);
                h.owner.converge(&desired("run", "active")).await.unwrap();
            }
            assert_eq!(
                h.sent("lost").await.len(),
                1,
                "pending {pending}, {phase:?}"
            );
            assert_eq!(
                h.owner.losses(THREAD),
                u32::from(phase == Some(Phase::Failed))
            );
            assert_eq!(h.owner.store.get(THREAD).unwrap(), &source);
            assert!(h.placement.preflight_requests.lock().unwrap().is_empty());
            assert!(h.placement.calls().is_empty());
        }
    }
}

#[tokio::test]
async fn migration_preflight_refusal_keeps_ready_agent_health_recovery() {
    let mut failures = Vec::new();
    for migration in ["capability", "pending-capability", "image"] {
        for healthy in [false, true] {
            let image = migration == "image";
            let action = if image { "workspace_lost" } else { "lost" };
            let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle(action, 200)]).await;
            let key = if image {
                changed_image_docker_workspace(&mut h)
            } else {
                h.owner
                    .store
                    .update(THREAD, |mut record| {
                        record.authority.as_mut().unwrap().runtime =
                            crate::openshell::runtime::Runtime::Standard;
                        record
                    })
                    .unwrap();
                THREAD.to_owned()
            };
            let work = if image {
                // Quiet, so the image replacement is due and asks for the preflight.
                let mut work = active_workspace();
                work["quietSeconds"] = json!(3600);
                let activity = super::agent_activity::Activity::new();
                activity.idle_for(3600);
                h.owner.activity.insert(key.clone(), activity);
                work
            } else {
                desired("run", "active")
            };
            let health = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/eve/v1/health"))
                .respond_with(ResponseTemplate::new(if healthy { 200 } else { 503 }))
                .mount(&health)
                .await;
            h.owner
                .store
                .update(&key, |mut record| {
                    record.port = health.address().port();
                    record
                })
                .unwrap();
            // The local agent fixture supplies the actual HTTP health boundary.
            h.owner.tunnels.insert(
                key.clone(),
                [tokio::spawn(async {}), tokio::spawn(async {})],
            );
            if migration == "pending-capability" {
                let record = h.owner.store.get(&key).unwrap();
                let create = h
                    .owner
                    .promotion_create(record, &work, false, "tm-thread1-4", false)
                    .unwrap();
                h.owner
                    .store
                    .update(&key, |mut record| {
                        record.promotion = Some(state::Promotion {
                            target_name: "tm-thread1-4".into(),
                            target_id: None,
                            generation: 4,
                            requests: vec!["request-docker".into()],
                            workspace_image_revision: None,
                            create: Some(create),
                            size: None,
                            step_up: false,
                            admission_started: None,
                            refused_targets: Vec::new(),
                            identity: None,
                            refused_creates: 0,
                            unready_sources: 0,
                            trigger: None,
                            capacity_wait: None,
                        });
                        record
                    })
                    .unwrap();
            }
            h.placement
                .docker_requests
                .lock()
                .unwrap()
                .push("request-docker".into());
            *h.placement.preflight_fails.lock().unwrap() = true;
            let before = h.owner.store.get(&key).unwrap().clone();
            let first = h.owner.converge(&work).await;
            let opened = h.owner.starting_since.contains_key(&key);
            let early_loss = h.sent(action).await.len();
            if !healthy {
                h.owner.starting_since.insert(
                    key.clone(),
                    Instant::now() - STARTUP_WINDOW - Duration::from_secs(1),
                );
                h.owner.next_check.remove(&key);
                let _ = h.owner.converge(&work).await;
            }
            let probes = health.received_requests().await.unwrap().len();
            let losses = h.sent(action).await.len();
            // The owner notes when it first saw the image behind; nothing else changes.
            // A failed image copy check also holds the update (`image_copy_fits`).
            let unchanged = Record {
                image_behind_since: None,
                image_update_held: None,
                ..h.owner.store.get(&key).unwrap().clone()
            };
            if first.is_err()
                || probes == 0
                || early_loss != 0
                || losses != usize::from(!healthy)
                || opened == healthy
                || unchanged != before
                || h.placement.preflight_requests.lock().unwrap().is_empty()
                || !h.placement.create_requests.lock().unwrap().is_empty()
                || !h.placement.delete_requests.lock().unwrap().is_empty()
            {
                failures.push((
                    migration, healthy, first, probes, opened, early_loss, losses,
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "migration preflight masked ordinary health: {failures:?}"
    );
}

#[tokio::test]
async fn fallback_start_joins_an_automatic_restart_before_stopping() {
    for phase in [Phase::Provisioning, Phase::Starting, Phase::Ready] {
        let placement = Scripted::default();
        placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(NAME.into(), (SANDBOX.into(), Phase::Failed));
        *placement.start_transition.lock().unwrap() = Some((SANDBOX.into(), phase));
        placement::start(&placement, &Authority::default(), NAME, SANDBOX)
            .await
            .unwrap();
        assert_eq!(
            placement.calls(),
            [format!("start {NAME}"), format!("start {NAME}")]
        );
    }
}

#[tokio::test]
async fn fallback_start_joins_an_automatic_restart_that_refuses_stop() {
    for phase in [Phase::Provisioning, Phase::Starting, Phase::Ready] {
        let placement = Scripted::default();
        placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(NAME.into(), (SANDBOX.into(), Phase::Failed));
        *placement.start_transition.lock().unwrap() = Some((SANDBOX.into(), Phase::Failed));
        *placement.stop_transition.lock().unwrap() =
            Some((SANDBOX.into(), phase, tonic::Code::FailedPrecondition));
        placement::start(&placement, &Authority::default(), NAME, SANDBOX)
            .await
            .unwrap();
        assert_eq!(
            placement.calls(),
            [
                format!("start {NAME}"),
                format!("stop {NAME}"),
                format!("start {NAME}")
            ]
        );
    }
}

#[tokio::test]
async fn fallback_start_rejects_changed_identity_and_preserves_stop_errors() {
    for (before_stop, new_id, phase, code) in [
        (
            true,
            "different-id",
            Phase::Starting,
            tonic::Code::FailedPrecondition,
        ),
        (
            false,
            "different-id",
            Phase::Starting,
            tonic::Code::FailedPrecondition,
        ),
        (
            false,
            SANDBOX,
            Phase::Failed,
            tonic::Code::FailedPrecondition,
        ),
        (
            false,
            SANDBOX,
            Phase::Starting,
            tonic::Code::PermissionDenied,
        ),
        (
            false,
            SANDBOX,
            Phase::Starting,
            tonic::Code::ResourceExhausted,
        ),
    ] {
        let placement = Scripted::default();
        placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(NAME.into(), (SANDBOX.into(), Phase::Failed));
        *placement.start_transition.lock().unwrap() = Some((
            if before_stop { new_id } else { SANDBOX }.into(),
            if before_stop { phase } else { Phase::Failed },
        ));
        if !before_stop {
            *placement.stop_transition.lock().unwrap() = Some((new_id.into(), phase, code));
        }
        let error = placement::start(&placement, &Authority::default(), NAME, SANDBOX)
            .await
            .unwrap_err();
        if before_stop {
            assert!(error.to_string().contains("identity changed"));
            assert_eq!(placement.calls(), [format!("start {NAME}")]);
        } else {
            assert_eq!(error.downcast_ref::<tonic::Status>().unwrap().code(), code);
            assert!(error.to_string().contains("stop was refused"));
            assert_eq!(
                placement.calls(),
                [format!("start {NAME}"), format!("stop {NAME}")]
            );
        }
    }
}

#[path = "workspace/image_tests.rs"]
mod workspace_image_tests;

#[path = "workspace/running_commands_tests.rs"]
mod running_commands_tests;

/// The docker gate in the sandbox only words the refusal; something in the sandbox can call
/// the request wrapper past it. That request must not move the sandbox either.
#[tokio::test]
async fn a_project_with_docker_off_never_moves_to_docker_even_past_the_gate() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record
        })
        .unwrap();
    h.placement
        .docker_requests
        .lock()
        .unwrap()
        .push(uuid::Uuid::new_v4().to_string());
    let mut work = desired("run", "ready");
    work["delivery"] = json!({"docker":"off","size":"standard","largestSize":"large"});
    h.owner.converge(&work).await.unwrap();
    assert!(h.sent("lost").await.is_empty());
    assert!(h.owner.store.get(THREAD).unwrap().promotion.is_none());
}

#[tokio::test]
async fn a_step_up_stops_at_the_projects_largest_size() {
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner.config.step_up_runtimes = vec![Runtime::Docker];
    h.owner.config.thread_sizes = vec![
        super::delivery::size::Size::Standard,
        super::delivery::size::Size::Large,
    ];
    *h.placement.oom_kills.lock().unwrap() = Some(1);
    let mut work = desired("run", "ready");
    work["delivery"] = json!({"docker":"automatic","size":"standard","largestSize":"standard"});
    h.owner.converge(&work).await.unwrap();
    assert!(
        h.sent("lost").await.is_empty(),
        "Standard is this project's largest size"
    );
    // A largest size the host does not offer does not move it either.
    h.owner.config.thread_sizes = vec![super::delivery::size::Size::Standard];
    work["delivery"]["largestSize"] = "large".into();
    h.owner.next_check.clear();
    h.owner.converge(&work).await.unwrap();
    assert!(
        h.sent("lost").await.is_empty(),
        "this host offers only Standard"
    );
}

#[tokio::test]
async fn a_new_sandbox_starts_at_the_projects_size_and_with_docker_when_always_on() {
    use super::delivery::size::Size;
    use crate::openshell::runtime::Runtime;
    let mut h = Harness::thread(None, vec![]).await;
    let mut work = desired("run", "requested");
    work["delivery"] = json!({"docker":"always","size":"large","largestSize":"large"});
    // Without declared sizes and a standard runtime, the base placement stays.
    let authority = h.owner.new_thread_authority(&work).unwrap();
    assert_eq!(
        (authority.runtime, authority.size),
        (Runtime::Docker, Size::Standard)
    );
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.config.step_up_runtimes = vec![Runtime::Standard, Runtime::Docker];
    h.owner.config.thread_sizes = vec![Size::Standard, Size::Large];
    let authority = h.owner.new_thread_authority(&work).unwrap();
    assert_eq!(
        (authority.runtime, authority.size),
        (Runtime::Docker, Size::Large)
    );
    work["delivery"]["docker"] = "automatic".into();
    let authority = h.owner.new_thread_authority(&work).unwrap();
    assert_eq!(
        (authority.runtime, authority.size),
        (Runtime::Standard, Size::Large)
    );
}

/// Sets every replaced sandbox's `replacedAt` of the workspace record to `days` ago.
fn age_replaced(h: &mut Harness, key: &str, days: u64) {
    let at = super::workspace::image::now() - days * 24 * 60 * 60;
    h.owner
        .store
        .update(key, |record| Record {
            replaced: record
                .replaced
                .into_iter()
                .map(|mut old| {
                    if old["replacedAt"].is_u64() {
                        old["replacedAt"] = json!(at);
                    }
                    old
                })
                .collect(),
            ..record
        })
        .unwrap();
}

/// Paced sweeps for `env`, enough to reach every replaced sandbox more than once.
async fn sweep(h: &mut Harness, env: &Value) {
    for _ in 0..20 {
        h.owner.reconcile_replaced_workspace_compute(env).await;
        h.owner.retained_checks.clear();
        h.owner.next_retained_cleanup = Instant::now();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// An archived project's workspace stays stopped: the sandbox Studio records for it is
/// kept past the retention period, with no retention time, while another predecessor
/// is deleted.
#[tokio::test]
async fn a_stopped_workspace_keeps_the_sandbox_studio_records() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    let eight_days_ago = super::workspace::image::now() - 8 * 24 * 60 * 60;
    h.owner
        .store
        .update(&key, |record| {
            let mut kept = record.replaced[0].clone();
            kept["replacedAt"] = json!(eight_days_ago);
            cleanup::mark_copied(&mut kept);
            let mut older = kept.clone();
            older["name"] = json!("tw-project1-2");
            older["sandboxId"] = json!("older-sandbox");
            Record {
                replaced: vec![older, kept],
                ..record
            }
        })
        .unwrap();
    h.placement.sandboxes.lock().unwrap().insert(
        "tw-project1-2".into(),
        ("older-sandbox".into(), Phase::Stopped),
    );
    let mut stopped = active_workspace();
    stopped["want"] = json!("stop");
    stopped["phase"] = json!("suspended");
    sweep(&mut h, &stopped).await;
    let replaced = h.owner.store.get(&key).unwrap().replaced.clone();
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0]["sandboxId"], json!(SANDBOX));
    assert!(replaced[0]["replacedAt"].is_null(), "{replaced:?}");
    let calls = h.placement.calls();
    assert!(
        calls.contains(&"delete tw-project1-2".to_owned()),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&"delete tw-project1".to_owned()),
        "{calls:?}"
    );
}

/// An archived project's image update paused when it was archived (a move recorded with no
/// attempt in flight): the sandboxes the workspace already replaced still start their
/// retention, the one Studio records is kept, and the paused move is left for a wake.
/// While Studio wants the workspace running, a recorded move still holds the stamps.
#[tokio::test]
async fn a_paused_move_on_a_stopped_workspace_still_starts_retention() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    let paused: super::state::Promotion = serde_json::from_value(json!({
        "targetName": "tw-project1-5", "targetId": "move-target", "generation": 4,
        "requests": [], "workspaceImageRevision": "sha256:next"}))
    .unwrap();
    h.owner
        .store
        .update(&key, |record| {
            let mut older = record.replaced[0].clone();
            older["name"] = json!("tw-project1-2");
            older["sandboxId"] = json!("older-sandbox");
            Record {
                replaced: vec![older, record.replaced[0].clone()],
                promotion: Some(paused.clone()),
                ..record
            }
        })
        .unwrap();
    h.placement.sandboxes.lock().unwrap().insert(
        "tw-project1-2".into(),
        ("older-sandbox".into(), Phase::Stopped),
    );
    // Running: the recorded move may proceed, so nothing is stamped.
    let running = active_workspace();
    sweep(&mut h, &running).await;
    let record = h.owner.store.get(&key).unwrap().clone();
    assert!(
        record
            .replaced
            .iter()
            .all(|old| old["replacedAt"].is_null()),
        "{record:?}"
    );
    // Archived and stopped: the move is paused and retention starts.
    let mut stopped = active_workspace();
    stopped["want"] = json!("stop");
    stopped["phase"] = json!("suspended");
    sweep(&mut h, &stopped).await;
    let record = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(
        record.promotion,
        Some(paused),
        "the paused move is left as it was"
    );
    let older = record
        .replaced
        .iter()
        .find(|old| old["name"] == "tw-project1-2")
        .unwrap();
    assert!(older["replacedAt"].is_u64(), "{record:?}");
    let kept = record
        .replaced
        .iter()
        .find(|old| old["sandboxId"] == SANDBOX)
        .unwrap();
    assert!(kept["replacedAt"].is_null(), "{record:?}");
    assert_eq!(kept["keptRecorded"], json!(true));
    let calls = h.placement.calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("delete")),
        "{calls:?}"
    );
}

/// An archived project unarchived and woken 8 days after its sandbox was replaced: the
/// sandbox Studio recorded through the archive is kept while Studio still records it,
/// whatever Studio wants, and for 7 days after Studio records the successor.
#[tokio::test]
async fn an_unarchived_workspace_keeps_its_recorded_sandbox_for_a_full_retention() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    // Stamped during the archive by an owner without this rule: 8 days already ran.
    h.owner
        .store
        .update(&key, |record| Record {
            replaced: record
                .replaced
                .into_iter()
                .map(|mut old| {
                    old["replacedAt"] = json!(0);
                    cleanup::mark_copied(&mut old);
                    old
                })
                .collect(),
            ..record
        })
        .unwrap();
    age_replaced(&mut h, &key, 8);
    let mut archived = active_workspace();
    archived["want"] = json!("stop");
    archived["phase"] = json!("suspended");
    sweep(&mut h, &archived).await;
    let kept = h.owner.store.get(&key).unwrap().replaced.clone();
    assert_eq!(kept.len(), 1);
    assert!(
        kept[0]["replacedAt"].is_null(),
        "the archive clock is cleared: {kept:?}"
    );
    assert_eq!(kept[0]["keptRecorded"], json!(true));

    // Unarchived and woken: Studio still records it until the successor is activated.
    let woken = active_workspace();
    sweep(&mut h, &woken).await;
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
    assert!(
        !h.placement
            .calls()
            .contains(&"delete tw-project1".to_owned()),
        "kept while Studio records it, though it wants the workspace to run"
    );

    // Studio serves the successor: the 7 days start now.
    let mut served = active_workspace();
    served["sandboxId"] = json!("successor-sandbox");
    sweep(&mut h, &served).await;
    let started = h.owner.store.get(&key).unwrap().replaced.clone();
    assert_eq!(started.len(), 1);
    assert!(started[0]["replacedAt"].is_u64(), "{started:?}");
    assert!(started[0]["keptRecorded"].is_null(), "{started:?}");
    age_replaced(&mut h, &key, 6);
    sweep(&mut h, &served).await;
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
    assert!(
        !h.placement
            .calls()
            .contains(&"delete tw-project1".to_owned()),
        "still within its 7 days"
    );
    age_replaced(&mut h, &key, 8);
    sweep(&mut h, &served).await;
    assert!(h.owner.store.get(&key).unwrap().replaced.is_empty());
    assert!(
        h.placement
            .calls()
            .contains(&"delete tw-project1".to_owned())
    );
}

/// A replaced workspace's copied disk is kept, stopped, for the retention period, and then
/// deleted by the paced cleanup on every install; the record forgets it.
#[tokio::test]
async fn a_replaced_workspace_is_deleted_after_its_retention() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let key = retained_workspace_predecessor(&mut h);
    // Studio serves the successor, so it no longer records the replaced sandbox.
    let mut env = active_workspace();
    env["sandboxId"] = json!("successor-sandbox");
    // The first pass starts its retention and stops it; nothing is deleted.
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(h.owner.reconcile_replaced_workspace_compute(&env).await);
    let record = h.owner.store.get(&key).unwrap().clone();
    assert!(record.replaced[0]["replacedAt"].is_u64());
    assert!(
        !h.placement
            .calls()
            .iter()
            .any(|call| call.starts_with("delete"))
    );
    // Eight days later it goes.
    let eight_days_ago = super::workspace::image::now() - 8 * 24 * 60 * 60;
    h.owner
        .store
        .update(&key, |record| Record {
            replaced: record
                .replaced
                .into_iter()
                .map(|mut old| {
                    old["replacedAt"] = json!(eight_days_ago);
                    cleanup::mark_copied(&mut old);
                    old
                })
                .collect(),
            ..record
        })
        .unwrap();
    h.owner.retained_checks.clear();
    h.owner.next_retained_cleanup = Instant::now();
    for _ in 0..50 {
        h.owner.reconcile_replaced_workspace_compute(&env).await;
        if h.owner.store.get(&key).unwrap().replaced.is_empty() {
            break;
        }
        h.owner.next_retained_cleanup = Instant::now();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(h.owner.store.get(&key).unwrap().replaced.is_empty());
    assert!(
        h.placement
            .calls()
            .contains(&"delete tw-project1".to_owned())
    );
    assert!(
        !h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tw-project1")
    );
}

include!("keep_workspace_tests.rs");
include!("changed_connection_tests.rs");
include!("proof_rotation_tests.rs");
