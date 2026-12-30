//! Host lifecycle owner for every sandbox: delivery sandboxes and Chief's team workspaces
//! (ADR 0005/0006).
//!
//! System records what each thread or project needs; this owner acts on it:
//! it creates, wakes and stops the provider environment, uploads one
//! generation's binding and derived key, and reports each transition back.
//! It holds the lifecycle bearer and gateway configuration; neither enters a
//! workload. System's generation checks refuse stale or concurrent owners.
//!
//! Layout (decision "The sandbox owner keeps shared lifecycle code at its root, delivery
//! sandboxes in delivery and Chief's workspace in workspace"):
//! - this root holds what both kinds share: the owner loop and its records, placement,
//!   presence checks, readiness, backoff and gates, boot files, relays, tunnels, routes,
//!   lifecycle reports to Studio and the durable transfer engine;
//! - [`delivery`] holds what only a thread's delivery sandbox does: its creation, start,
//!   stop and retirement, sizes and step-up, the Docker gate and moves to Docker, code
//!   checkpoints, media, previews, preparation files and the wind-down before a stop;
//! - [`workspace`] holds what only Chief's shared team workspace does: provisioning,
//!   waking, stopping and replacing it, its start status, image revision and quiet-time
//!   agent upgrades. It is persistent and never moves to Docker.
mod agent_activity;
mod agent_bundle;
mod alert;
mod backoff;
mod boot;
mod capacity;
mod cleanup;
mod config;
#[cfg(test)]
mod deletion_tests;
mod delivery;
mod drain;
#[cfg(test)]
mod exec_status_tests;
mod identity_wait;
mod ingress;
mod kept_disks;
mod model_relay;
mod placement;
mod presence;
mod promotion;
mod promotion_transfer;
mod proof_rotation;
mod providers;
mod readiness;
#[cfg(test)]
mod recovery_tests;
mod relay;
mod replaced_releases;
mod route;
mod sandbox_access;
mod state;
mod step_timing;
#[cfg(test)]
mod test_ports;
#[cfg(test)]
mod transfer_tests;
mod tunnel;
mod workspace;

use anyhow::{Context, Result, bail};
use config::Config;
use delivery::{docker_github_providers, thread_authority, thread_providers};
use placement::{Authority, Create, Placement, SYSTEM_PLACEMENT_ACTOR};
use presence::{Failure, Presence};
use serde_json::{Value, json};
use state::{Record, Store, workspace_key};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;
use workspace::{WORKSPACE_PORT_OFFSET, workspace_authority};

pub fn main(arguments: &[String]) -> i32 {
    log_warnings();
    let outcome = proof_rotation::parse(arguments).and_then(|(request, arguments)| {
        let config = Config::parse(&arguments)?;
        let runtime = tokio::runtime::Runtime::new()?;
        let outcome = runtime.block_on(async {
            let stop = drain::stop_requests();
            let mut owner = Owner::new(config).await?;
            if let Some(command) = request {
                let receipt = if command.abandon {
                    owner.abandon_proof(command.request).await?
                } else {
                    owner.rotate_proof(command.request).await?
                };
                println!("{}", serde_json::to_string(&receipt)?);
                Ok(())
            } else {
                owner.serve(stop).await
            }
        });
        // The exit must not wait for a background task that never ends.
        runtime.shutdown_background();
        outcome
    });
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("sandbox owner: {error:#}");
            1
        }
    }
}

/// Sends the owner's `tracing` events to standard error, warnings and errors unless
/// `RUST_LOG` says otherwise. Standard output stays the JSON event journal. Without a
/// subscriber every warning in this process was dropped: the relays' failures (which
/// hop, how long) never reached the service log.
fn log_warnings() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("warn,{}=info", step_timing::TARGET)));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(filter)
        .try_init();
}

struct Owner {
    config: Config,
    placement: Arc<dyn Placement>,
    store: Store,
    http: reqwest::Client,
    tunnels: HashMap<String, [JoinHandle<()>; 2]>,
    /// Whether the latest connection through each environment's agent tunnel was
    /// declined by the gateway or Access, so a failed probe learned nothing.
    refused: HashMap<String, tunnel::Refused>,
    relays: HashMap<String, JoinHandle<()>>,
    /// When each forwarded sandbox's agent last called through its relays.
    activity: HashMap<String, std::sync::Arc<agent_activity::Activity>>,
    /// The model relay workers with a hosted call in hand, which a stop waits for.
    drain: drain::Drain,
    ingress: Arc<ingress::Ingress>,
    routes: route::Routes,
    model_broker: bool,
    /// Provider references verified by this owner process, per sandbox generation.
    checked_provider_bindings: HashMap<String, (i64, i64, Vec<String>)>,
    /// Provider sets already released from stopped sandboxes. Kept separate so
    /// a later run still attaches providers this pass only detached.
    released_stopped_providers: HashMap<String, (i64, i64, Vec<String>)>,
    /// Each thread's Settings > Delivery from Studio's latest desired state.
    delivery: HashMap<String, delivery::size::Delivery>,
    /// When each serving environment is next checked against the provider.
    next_check: HashMap<String, Instant>,
    /// Checks in a row that found each environment's generation not serving; they
    /// lengthen the wait before the next one (`recheck_pause`).
    idle_checks: HashMap<String, (i64, u32)>,
    /// The generation each environment's last check found serving. A provider
    /// revision Studio reports unapplied for that generation is refreshed at once,
    /// not at the next check (`Owner::converge`).
    served: HashMap<String, i64>,
    /// Paces provider refreshes that keep failing, per environment.
    provider_refreshes: providers::RefreshPacing,
    /// Provider installation waits must not hold up another project's startup.
    provider_updates: HashMap<String, providers::Pending>,
    /// Disks of replaced workspaces to tell people about (`kept_disks.rs`).
    kept_disks: kept_disks::KeptDisks,
    /// Providers to detach from sandboxes that were replaced (`replaced_releases.rs`).
    replaced_releases: replaced_releases::ReplacedReleases,
    /// When each environment was first seen not serving once placed on a node
    /// (starting, or its agent not answering); this is bounded by STARTUP_WINDOW.
    starting_since: HashMap<String, Instant>,
    /// When each environment was first seen waiting for a node. One Studio holds as serving
    /// is reported lost after CAPACITY_WINDOW; its sandbox goes on waiting.
    unschedulable_since: HashMap<String, Instant>,
    /// Losses counted against each environment's current sandbox, with the ID of the
    /// sandbox they were counted against, so a replacement starts again from none.
    /// Recovery escalates on them (see `InPlace::after`). The one counting rule, which
    /// `Owner::lose` applies:
    /// - `Loss::Counted` is evidence this sandbox cannot serve: its agent never answered
    ///   a readiness wait, or stayed unanswered or in a non-serving phase beyond
    ///   STARTUP_WINDOW, or the owner's own commands in it kept failing beyond
    ///   STARTUP_WINDOW (`exec_failed`).
    /// - `Loss::Uncounted` is a loss the owner decides or cures itself: a stale binding
    ///   (its leftover boot is cleared), a generation no boot of this process runs, a
    ///   sandbox stopped, deleting or gone, or one that waits to start.
    /// - `Loss::Planned` is no loss: the owner restarts a healthy workspace itself for a
    ///   new agent, image or grant.
    /// - A refusal by the gateway or Access itself (`backoff::refused_by_caller`) is no
    ///   loss: it says nothing about the sandbox, so the owner backs off and keeps the
    ///   generation.
    ///
    /// A healthy answer clears the count.
    counted_losses: HashMap<String, (String, u32)>,
    /// When commands in each environment's sandbox first failed (for example its
    /// supervisor's token went stale on a gateway restart); bounded by STARTUP_WINDOW.
    exec_failing_since: HashMap<String, Instant>,
    /// Moves to Docker the sandbox's own helper refused in a row, per thread
    /// (`Owner::move_refused`). The third replaces the sandbox on Docker.
    move_refusals: HashMap<String, u32>,
    /// When the provider first refused to start each environment's existing sandbox, and how
    /// often since (`Owner::start_keeps_failing`).
    start_failing: HashMap<String, (Instant, u32)>,
    /// When the volume behind each environment's disk was first seen gone, and how often
    /// since (`Owner::disk_stays_lost`). Apart from `start_failing`: refusals from before
    /// say nothing about the disk.
    disk_lost: HashMap<String, (Instant, u32)>,
    capacity: capacity::Capacity,
    /// Team workspaces and threads whose own sandbox waits to start
    /// (`workspace/start_wait.rs`, `delivery/start_wait.rs`).
    start_waits: workspace::start_wait::StartWaits,
    /// Paces retries of failed work per thread or project.
    backoff: backoff::Backoff,
    /// Booted generations whose agent has not answered yet, by record key. Their
    /// readiness wait runs off the convergence loop, so one environment that never
    /// serves does not delay every other thread and workspace behind it.
    booting: HashMap<String, Booting>,
    /// Generations System holds as starting whose boot the gateway or Access declined
    /// part-way, by record key. The next pass boots the same generation again
    /// (`Owner::resume_refused_boot`).
    refused_boots: HashMap<String, RefusedBoot>,
    /// The generation of each thread whose agent turn was asked to end before a stop
    /// (`wind_down`), so it is asked once.
    wound_down: HashMap<String, i64>,
    /// One provider mutation at a time per workspace, independent of other workspaces.
    workspace_steps: HashMap<String, workspace::lifecycle::Pending>,
    /// A transfer keeps its source authoritative while other environments converge.
    promotions: HashMap<String, promotion_transfer::Pending>,
    /// Targets a copy failed in, noted by the transfer tasks themselves.
    failed_copies: promotion_transfer::FailedCopies,
    /// The generation this owner last adopted per environment (`adopt_served_boot`),
    /// so a generation is adopted once: if that wait fails, it is reported lost.
    adopted_boots: HashMap<String, i64>,
    replaced_stops: HashMap<String, cleanup::RetainedStops>,
    retained_cleanup: Option<cleanup::RetainedStops>,
    retained_checks: HashMap<String, Instant>,
    /// The workspace the owner last ended for its image, and when
    /// (`workspace/image.rs`).
    image_replacement: Option<(String, Instant)>,
    /// The workspaces whose update waits for a running command
    /// (`workspace/running_commands.rs`).
    command_waits: HashMap<String, workspace::running_commands::Wait>,
    /// Alerts an operator must hear about (`alert.rs`).
    alerts: alert::Alerts,
    /// Team workspaces that want to run without a ready sandbox (`workspace/ready_watch.rs`).
    ready_watch: workspace::ready_watch::ReadyWatch,
    next_retained_cleanup: Instant,
    /// Failed start publications reconcile on every desired-state poll, even when
    /// provider work is backed off or parked.
    workspace_start_status: HashMap<String, Value>,
    /// Journaled cleanup RPCs may wait on a driver without stalling other environments.
    deletions: HashMap<String, cleanup::Pending>,
    /// Threads whose pause or deletion the provider still carries out
    /// (`delivery/stopping.rs`). Other environments converge meanwhile.
    ending: HashMap<String, delivery::stopping::Ending>,
    /// One for each sandbox of a finished thread that may be deleted at the same time.
    deletion_turns: Arc<tokio::sync::Semaphore>,
    /// The generation each thread had at the start that `log_start` logged last.
    starts_begun: HashMap<String, i64>,
}

/// Readiness publication runs independently; local accounting and cleanup stay on
/// the owner loop. Ending the owner cancels its pending publications.
impl Drop for Owner {
    fn drop(&mut self) {
        for pending in self.provider_updates.values() {
            pending.task.abort();
        }
        self.replaced_releases.abort();
        for pending in self.deletions.values() {
            pending.task.abort();
        }
        for pending in self.promotions.values() {
            pending.task.abort();
        }
        for pending in self.workspace_steps.values() {
            pending.task.abort();
        }
        if let Some(pending) = &self.retained_cleanup {
            pending.task.abort();
        }
        for pending in self.replaced_stops.values() {
            pending.task.abort();
        }
        for booting in self.booting.values() {
            booting.cancel();
        }
    }
}

/// A generation that is booted and activated, waiting for its agent to answer.
struct Booting {
    probe: JoinHandle<Result<readiness::Outcome>>,
    ready: Ready,
    reservation: Option<route::Reservation>,
}

impl Booting {
    fn cancel(&self) {
        if let Some(reservation) = &self.reservation {
            reservation.cancel();
        }
        self.probe.abort();
    }
}

/// An activated generation whose boot the gateway or Access declined before its last
/// file was placed (see `backoff::refused_by_caller`), or whose call Access answered
/// 401 because the owner's token was not accepted. The refusal says nothing about
/// the sandbox, whose launcher still waits for this boot, so the owner places the same
/// boot again instead of spending a generation and a sandbox restart on it. The
/// activation holds the generation's key and stays in memory only: an owner that
/// restarts reports the generation unbooted as before.
struct RefusedBoot {
    binding: boot::Binding,
    activation: Value,
    ready: Ready,
    /// When the boot was first declined; resuming is bounded by STARTUP_WINDOW.
    since: Instant,
}

/// What reports a booted generation ready once its agent answers.
#[derive(Clone)]
enum Ready {
    Thread {
        thread: String,
        sandbox: String,
        generation: i64,
        binding: String,
        started: Instant,
    },
    Workspace {
        project: String,
        sandbox: String,
        generation: i64,
        binding: String,
        started: Instant,
    },
}

impl Ready {
    /// The owner record this generation belongs to.
    fn key(&self) -> String {
        match self {
            Self::Thread { thread, .. } => thread.clone(),
            Self::Workspace { project, .. } => workspace_key(project),
        }
    }

    /// The sandbox and binding this generation booted.
    fn booted(&self) -> (&str, &str) {
        match self {
            Self::Thread {
                sandbox, binding, ..
            }
            | Self::Workspace {
                sandbox, binding, ..
            } => (sandbox, binding),
        }
    }

    fn subject(&self) -> &str {
        match self {
            Self::Thread { thread, .. } => thread,
            Self::Workspace { project, .. } => project,
        }
    }

    fn generation(&self) -> i64 {
        match self {
            Self::Thread { generation, .. } | Self::Workspace { generation, .. } => *generation,
        }
    }

    fn elapsed(&self) -> Duration {
        match self {
            Self::Thread { started, .. } | Self::Workspace { started, .. } => started.elapsed(),
        }
    }
}

/// How a booted generation's readiness wait ended.
enum Readiness {
    /// Reported ready, reported lost, or failed for the subject's backoff to retry.
    Settled(Result<()>),
    /// Nothing was learned about the sandbox (the gateway or Access declined, or the
    /// owner's commands are failing within their window): wait again after backoff.
    Again(anyhow::Error),
}

/// Whether a reported loss counts toward replacing the sandbox (see `Owner::counted_losses`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loss {
    Counted,
    Uncounted,
    /// Nothing is lost: the owner ends a workspace's healthy generation to restart it with
    /// a new agent, image or grant, and its files stay. Recorded as `workspace_restarting`.
    Planned,
}

/// The gateway's answer to a replayed create whose first admission never succeeded.
fn refused_replay(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<tonic::Status>()
        .is_some_and(|status| status.code() == tonic::Code::FailedPrecondition)
}

/// Counts one more time that `key` was seen in a state; true once the times number at
/// least three and span `window`.
fn lasts(
    seen: &mut HashMap<String, (Instant, u32)>,
    key: &str,
    now: Instant,
    window: Duration,
) -> bool {
    let (since, count) = seen.entry(key.to_owned()).or_insert((now, 0));
    *count += 1;
    *count >= 3 && now.duration_since(*since) >= window
}

/// How recovery reuses a recorded sandbox, by the losses counted against it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InPlace {
    /// Start the stopped sandbox; its entry boots the next generation.
    Start,
    /// Stop and start the sandbox, keeping its files.
    Reboot,
    /// Delete the sandbox and create a successor.
    Replace,
}

/// Losses counted against a sandbox from which it is replaced (`InPlace::after`).
const REPLACE_AFTER_LOSSES: u32 = 3;

impl InPlace {
    /// `losses` are those `Owner::counted_losses` counted against this sandbox. A running
    /// sandbox's entry already consumed a boot (see
    /// `apps/agent/sandbox/entry.sh`), so starting it changes
    /// nothing; it reboots instead.
    fn after(losses: u32, running: bool) -> Self {
        match losses {
            0 | 1 if running => Self::Reboot,
            0 | 1 => Self::Start,
            2 => Self::Reboot,
            REPLACE_AFTER_LOSSES.. => Self::Replace,
        }
    }
}

/// A sandbox that has not served within this window is not serving. The preview open
/// page waits it out, so it lives in `system-identity`.
const STARTUP_WINDOW: Duration = system_identity::SANDBOX_START_WITHIN;
/// A sandbox waiting for a node, as while its node pool scales up, is not serving
/// after this window: Studio hears so, and an operator is alerted. It never costs the
/// sandbox (`delivery/start_wait.rs`). Its startup window opens once a node takes it. The
/// preview open page waits it out too.
const CAPACITY_WINDOW: Duration = system_identity::SANDBOX_CAPACITY_WITHIN;
/// What Studio wants of an environment, as a park remembers it. A park ends when any of it
/// changes. What Studio wants is part of it: a thread the owner gave up on may be stopped or
/// finished later, in the same phase and generation, and must then still be retired. Until
/// 24 December 2026 it was not, and kept its place until this process restarted.
fn park_state(want: &Value, phase: &Value, generation: &Value) -> String {
    format!("{want}:{phase}:{generation}")
}

/// Why a starting generation that no boot will report ready is reported lost.
const UNBOOTED: &str = "starting with no boot in progress";
/// Where the owner uploads a generation's boot; the entry consumes it into `current/`.
const BOOT: &str = "/sandbox/.system-minion/boot";
/// The binding the entry consumed, which the answering agent serves.
const SERVED_BINDING: &str = "/sandbox/.system-minion/current/binding.json";
/// A serving environment is checked against the provider this often.
// ponytail: one lookup and one probe per environment per check, sequential; the
// owner's access limit (600/min per tenant) caps this near 150 environments.
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// An environment that is not yet known to serve is checked this often.
const RECHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The wait before a generation that is not serving is checked again, by the
/// checks in a row that found it so: RECHECK_INTERVAL twice, then doubling up to
/// CHECK_INTERVAL. Every check is one access lookup against the owner's limit
/// (600 a minute for all its environments), whatever it answers. A
/// generation that serves within seconds is seen as soon as before; ten that stay
/// down, or whose lookups Access refuses, cost 2 lookups a minute each, not 12,
/// which alone spent the limit.
fn recheck_pause(idle_checks: u32) -> Duration {
    RECHECK_INTERVAL
        .saturating_mul(1 << idle_checks.saturating_sub(2).min(8))
        .min(CHECK_INTERVAL)
}

/// What System wants for one environment (ADR 0010).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    /// Serve the current generation, or bring up the next one.
    Run,
    /// Stay stopped: a planned suspension or idle workspace.
    Stop,
    /// Delete a finished thread's environment.
    Retire,
}

fn want(env: &Value) -> Result<Want> {
    Ok(match text(env, "want")? {
        "run" => Want::Run,
        "stop" => Want::Stop,
        "retire" => Want::Retire,
        other => bail!("unknown desired state {other}"),
    })
}

fn text<'a>(work: &'a Value, field: &str) -> Result<&'a str> {
    work[field]
        .as_str()
        .with_context(|| format!("pending work omitted {field}"))
}

fn compact(id: &str) -> String {
    id.chars().filter(|c| *c != '-').take(12).collect()
}

impl Owner {
    async fn new(config: Config) -> Result<Self> {
        let placement = sandbox_access::SandboxAccess::connect(
            config.sandbox_access.clone(),
            config.sandbox_workspace.clone(),
            config.identity_file.clone(),
            config.sandbox_access_ca.clone(),
        )
        .await?;
        let routes = route::Routes::default();
        let owner = Self::with_placement(config, Arc::new(placement), routes.clone())?;
        let audience =
            std::env::var("ADAM_STUDIO_SERVICE_AUDIENCE").unwrap_or_else(|_| "adam-studio".into());
        let listen = owner.config.ingress_listen;
        let served = routes.clone();
        tokio::spawn(async move {
            if let Err(error) = route::serve(listen, served, audience).await {
                eprintln!("sandbox owner: ingress stopped: {error:#}");
                std::process::exit(1);
            }
        });
        Ok(owner)
    }

    /// An owner over any placement; production connects sandbox access in `new`.
    fn with_placement(
        config: Config,
        placement: Arc<dyn Placement>,
        routes: route::Routes,
    ) -> Result<Self> {
        let store = Store::open(&config.root)?;
        let failed_copies = promotion_transfer::FailedCopies::new(&config.root);
        failed_copies.prune(
            &store
                .records
                .values()
                .filter_map(|record| record.promotion.as_ref())
                .filter_map(|intent| {
                    intent
                        .target_id
                        .as_ref()
                        .map(|id| promotion_transfer::FailedCopies::name(&intent.target_name, id))
                })
                .collect(),
        );
        Ok(Self {
            model_broker: crate::model_broker::owner_config()?.is_some(),
            ingress: Arc::new(ingress::Ingress::new(
                config.system_url.clone(),
                config.vault_dir.clone(),
            )?),
            store,
            failed_copies,
            adopted_boots: HashMap::new(),
            placement,
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(30))
                .build()?,
            checked_provider_bindings: HashMap::new(),
            released_stopped_providers: HashMap::new(),
            tunnels: HashMap::new(),
            refused: HashMap::new(),
            relays: HashMap::new(),
            activity: HashMap::new(),
            drain: drain::Drain::default(),
            routes,
            delivery: HashMap::new(),
            next_check: HashMap::new(),
            idle_checks: HashMap::new(),
            served: HashMap::new(),
            provider_refreshes: providers::RefreshPacing::default(),
            provider_updates: HashMap::new(),
            kept_disks: Default::default(),
            replaced_releases: Default::default(),
            starting_since: HashMap::new(),
            unschedulable_since: HashMap::new(),
            counted_losses: HashMap::new(),
            exec_failing_since: HashMap::new(),
            move_refusals: HashMap::new(),
            start_failing: HashMap::new(),
            disk_lost: HashMap::new(),
            capacity: Default::default(),
            start_waits: Default::default(),
            backoff: backoff::Backoff::default(),
            booting: HashMap::new(),
            refused_boots: HashMap::new(),
            wound_down: HashMap::new(),
            workspace_steps: HashMap::new(),
            promotions: HashMap::new(),
            replaced_stops: HashMap::new(),
            retained_cleanup: None,
            retained_checks: HashMap::new(),
            image_replacement: None,
            command_waits: HashMap::new(),
            alerts: alert::Alerts::from_env(),
            ready_watch: Default::default(),
            next_retained_cleanup: Instant::now(),
            workspace_start_status: HashMap::new(),
            deletions: HashMap::new(),
            ending: HashMap::new(),
            deletion_turns: Arc::new(tokio::sync::Semaphore::new(
                delivery::stopping::DELETIONS_AT_ONCE,
            )),
            starts_begun: HashMap::new(),
            config,
        })
    }

    /// The installation model credential, unless a model broker serves models.
    fn model_provider(&self) -> Option<String> {
        (!self.model_broker)
            .then(|| self.config.model_provider.clone())
            .flatten()
    }

    fn authority(&self, key: &str) -> Result<Authority> {
        self.store
            .get(key)?
            .authority
            .clone()
            .context("record lacks its placement authority")
    }

    async fn api(&self, body: Value) -> Result<Value> {
        readiness::api(
            &self.http,
            &self.config.identity,
            &self.config.system_url,
            body,
        )
        .await
    }

    /// Runs the owner until `stop` resolves (the platform's stop request, see
    /// `drain::stop_requests`). A stop request ends nothing at once: convergence,
    /// tunnels and callbacks keep running while the model relay workers finish the
    /// hosted calls they have in hand and the boots in progress end, for at most
    /// `drain::BOUND`; no generation starts meanwhile. Exiting then ends what is
    /// left, as any exit does.
    async fn serve(mut self, stop: impl Future<Output = ()>) -> Result<()> {
        let drain = self.drain.clone();
        let stopped = async {
            stop.await;
            let started = Instant::now();
            tracing::warn!(
                bound_seconds = drain::BOUND.as_secs(),
                "stop requested: waiting for hosted model calls and boots in progress"
            );
            (drain.finish(drain::BOUND).await, started.elapsed())
        };
        let (unfinished, waited) = tokio::select! {
            result = self.converge_forever() => return result,
            stopped = stopped => stopped,
        };
        self.store.record(json!({"event": "stopped",
            "unfinishedModelCalls": unfinished.model_calls,
            "unfinishedBoots": unfinished.boots, "waitedMs": waited.as_millis() as u64}));
        Ok(())
    }

    /// The convergence loop alone, without the stop handling of [`Self::serve`].
    #[cfg(test)]
    async fn run(mut self) -> Result<()> {
        self.converge_forever().await
    }

    async fn converge_forever(&mut self) -> Result<()> {
        // Convergence must not start while the issuer is starting, or while nothing
        // serves it at its address (a tenant whose route is not published).
        let mut wait = identity_wait::IdentityWait::new(Instant::now());
        while let Err(error) = self.config.identity.access_token().await {
            let now = Instant::now();
            if let Some(event) = wait.failed(&error.to_string(), now) {
                self.store.record(event);
            }
            tokio::time::sleep(wait.retry_after(now)).await;
        }
        if let Some(event) = wait.ready(Instant::now()) {
            self.store.record(event);
        }
        let mut budgeted = false;
        let mut next_provider_migration = Instant::now();
        loop {
            if Instant::now() >= next_provider_migration {
                if let Err(error) = self.migrate_legacy_providers().await {
                    self.store.record(
                        json!({"event":"provider_migration_pending","error":format!("{error:#}")}),
                    );
                }
                next_provider_migration = Instant::now() + Duration::from_secs(60);
            }
            self.settle_boots().await;
            self.advance_replaced_releases().await;
            // The thread sizes this host may place, which Studio offers in Settings > Delivery.
            let sizes: Vec<&str> = self
                .config
                .thread_sizes
                .iter()
                .map(|size| size.name())
                .collect();
            let mut request = json!({"action":"desired","sizes":sizes});
            if budgeted {
                request["sandboxCapacity"] =
                    self.capacity.report(Instant::now(), &self.store.records);
            }
            match self.api(request).await {
                Ok(desired) => {
                    budgeted = desired["sandboxBudget"] == true;
                    let environments = desired["environments"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    self.provider_updates.retain(|key, pending| {
                        !pending.task.is_finished()
                            || environments.iter().any(|env| {
                                let subject = if env["kind"] == "workspace" {
                                    env["projectId"].as_str().map(workspace_key)
                                } else {
                                    env["threadId"].as_str().map(str::to_owned)
                                };
                                subject.as_deref() == Some(key.as_str())
                            })
                    });
                    self.promotions.retain(|key, pending| {
                        !pending.task.is_finished()
                            || environments.iter().any(|env| {
                                let subject = if env["kind"] == "workspace" {
                                    env["projectId"].as_str().map(workspace_key)
                                } else {
                                    env["threadId"].as_str().map(str::to_owned)
                                };
                                subject.as_deref() == Some(key.as_str())
                            })
                    });
                    self.workspace_steps.retain(|_, pending| {
                        !pending.task.is_finished()
                            || environments.iter().any(|env| {
                                env["kind"] == "workspace" && &env["projectId"] == pending.project()
                            })
                    });
                    if self.capacity.subject().is_some_and(|thread| {
                        !environments
                            .iter()
                            .any(|env| env["threadId"] == thread && env["phase"] == "requested")
                    }) {
                        self.capacity.available();
                    }
                    self.ready_watch.retain(
                        &environments
                            .iter()
                            .filter(|env| env["kind"] == "workspace")
                            .filter_map(|env| env["projectId"].as_str().map(workspace_key))
                            .collect::<Vec<_>>(),
                    );
                    for env in environments {
                        let subject = env
                            .get("threadId")
                            .or(env.get("projectId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let state = park_state(&env["want"], &env["phase"], &env["generation"]);
                        let workspace_key = workspace_key(&subject);
                        if env["kind"] == "workspace" {
                            self.publish_workspace_start_status(&env).await;
                            self.reconcile_replaced_workspace_compute(&env).await;
                            self.watch_workspace_ready(&workspace_key, &env);
                            if env["want"] != "run" || env["phase"] == "active" {
                                self.start_waits.over(&subject);
                            }
                        } else {
                            self.watch_thread_wait(&subject, &env);
                            self.report_machine_wait(&subject, &env).await;
                        }
                        let key = if env["kind"] == "workspace" {
                            &workspace_key
                        } else {
                            &subject
                        };
                        // Studio passes on a person's retry only for a lost thread it wants to
                        // run. Nobody can end any other park, so it lapses: a stop or a
                        // deletion that gave up kept its thread's place until this process
                        // restarted.
                        let person_resumes = env["kind"] == "thread"
                            && env["want"] == "run"
                            && env["phase"] == "lost";
                        if !person_resumes
                            && self.backoff.lapse(
                                &subject,
                                Instant::now(),
                                workspace::ready_watch::PARK_LAPSE,
                            )
                        {
                            let event = if env["kind"] == "workspace" {
                                "workspace_park_lapsed"
                            } else {
                                "thread_park_lapsed"
                            };
                            self.store
                                .record(json!({"event": event, "subject": key, "state": state}));
                        }
                        let pending = self.promotions.contains_key(key)
                            || self.deletions.contains_key(key)
                            || self.ending.contains_key(key)
                            || (env["kind"] == "workspace"
                                && self.workspace_steps.contains_key(key));
                        // Studio reports the time of the person's last retry or message
                        // while the environment is lost; an older Studio reports none.
                        self.backoff.observe(
                            &subject,
                            env["resumeRequestedAt"].as_str().unwrap_or_default(),
                        );
                        self.backoff
                            .observe_providers(&subject, &env["providerRevision"].to_string());
                        self.backoff.resume_if_changed(&subject, &state);
                        if !pending
                            && (self.backoff.parked(&subject, &state)
                                || !self.backoff.ready(&subject, Instant::now()))
                        {
                            continue;
                        }
                        if self.awaiting_boot(&env, &subject) {
                            continue;
                        }
                        if env["kind"] == "workspace"
                            && !pending
                            && env["want"] == "run"
                            && matches!(
                                env["phase"].as_str(),
                                Some("requested" | "lost" | "suspended")
                            )
                            // One that waits keeps saying why between its attempts.
                            && !self.start_waits.shown(&subject, Instant::now())
                        {
                            self.workspace_start_status.insert(
                                subject.clone(),
                                json!({
                                    "action":"workspace_start_status", "projectId":subject,
                                    "generation":env["generation"], "phase":env["phase"],
                                    "status":"starting"
                                }),
                            );
                            self.publish_workspace_start_status(&env).await;
                        }
                        // A refusal on this poll also covers later creates on the same
                        // poll. Existing sandboxes, including wakes, still get their turn.
                        let new_thread = budgeted
                            && env["kind"] == "thread"
                            && env["want"] == "run"
                            && env["phase"] == "requested"
                            && env["sandboxId"].is_null();
                        if new_thread && self.capacity.cooling(Instant::now()) {
                            continue;
                        }
                        let result = self.converge(&env).await;
                        if new_thread
                            && let Err(error) = &result
                            && self.capacity.refused(key, error, Instant::now())
                        {
                            self.store
                                .record(json!({"event":"sandbox_quota_full","subject":key}));
                            continue;
                        }
                        if let Err(error) = &result {
                            self.start_waits.note(&subject, error, Instant::now());
                        }
                        if !self.promotions.contains_key(key)
                            && !self.deletions.contains_key(key)
                            && !self.ending.contains_key(key)
                            && (env["kind"] != "workspace"
                                || (!self.workspace_steps.contains_key(key)
                                    && !self.replaced_stops.contains_key(key)))
                        {
                            let (phase, generation) = if env["kind"] == "workspace" {
                                self.workspace_start_fence(
                                    &subject,
                                    &env["phase"],
                                    &env["generation"],
                                )
                            } else {
                                (env["phase"].clone(), env["generation"].clone())
                            };
                            let failure = self
                                .settle_converged(&subject, &env, (&phase, &generation), result)
                                .await;
                            if env["kind"] == "workspace"
                                && env["want"] == "run"
                                && matches!(
                                    env["phase"].as_str(),
                                    Some("requested" | "starting" | "lost" | "suspended")
                                )
                                && let Some((class, retry_at)) = failure
                            {
                                self.queue_workspace_start_failure(
                                    &subject,
                                    &phase,
                                    &generation,
                                    class,
                                    retry_at,
                                );
                                self.publish_workspace_start_status(&env).await;
                            }
                        }
                    }
                }
                Err(error) => {
                    // System may be restarting; its desired state is durable.
                    self.store.record(json!({"event": "poll_unavailable",
                        "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(self.config.interval_ms)).await;
        }
    }

    /// [`Self::settled`] for one environment the poll converged. A thread that this outcome
    /// parks for good is reported lost to Studio in the form it reads as "restarts stopped"
    /// (`minion::stopped_restarting`), so its thread stops reading as starting, says the
    /// sandbox is gone, and a person's retry or message (`resumeRequestedAt`) starts it
    /// again. Without the report Studio kept such a thread "running" forever (Foundry
    /// thread d69b0358, 1 Dec 2026: a move that refused a non-quiescent export three times).
    async fn settle_converged(
        &mut self,
        subject: &str,
        env: &Value,
        (phase, generation): (&Value, &Value),
        result: Result<()>,
    ) -> Option<(&'static str, Option<String>)> {
        let cause = result
            .as_ref()
            .err()
            .map(|error| backoff::journal_outcome(error).1);
        let tries = self.backoff.attempts(subject) + 1;
        let failure = self.settled(subject, &env["want"], phase, generation, result);
        // A failure with no retry time is a park (see `settled`).
        if env["kind"] == "thread"
            && env["want"] == "run"
            && matches!(failure, Some((_, None)))
            && let Some(cause) = cause
        {
            self.report_parked_thread(subject, generation, tries, &cause)
                .await;
        }
        failure
    }

    /// Tells Studio the owner stopped trying to bring thread `subject` up. Studio records it
    /// lost (or, already lost, records why it stays lost) and clears any pending retry, so
    /// the park waits for the next retry or message in the lost state Studio now shows.
    async fn report_parked_thread(
        &mut self,
        subject: &str,
        generation: &Value,
        tries: u32,
        cause: &str,
    ) {
        let reason = loss_reason(&format!(
            "restarts stopped after {tries} failed tries; last cause: {cause}"
        ));
        let body = json!({"action": "lost", "threadId": subject,
            "generation": generation, "reason": reason});
        let outcome = match self.api(body).await {
            Ok(_) => {
                self.backoff.park_after_loss(
                    subject,
                    &park_state(&json!("run"), &json!("lost"), generation),
                );
                "thread_parked_reported"
            }
            Err(error) if format!("{error:#}").contains("409") => "thread_parked_refused",
            Err(_) => "thread_parked_report_pending",
        };
        self.store
            .record(json!({"event": outcome, "subject": subject,
            "generation": generation, "reason": reason}));
    }

    /// Records one convergence outcome and returns only failures to report to Studio.
    /// A permanent failure parks the subject until what Studio wants of it, its phase or
    /// its generation changes.
    fn settled(
        &mut self,
        subject: &str,
        want: &Value,
        phase: &Value,
        generation: &Value,
        result: Result<()>,
    ) -> Option<(&'static str, Option<String>)> {
        if self.backoff.stopped_after_losses(subject) {
            return Some(("startup_failed", None));
        }
        let Err(error) = result else {
            self.backoff.succeeded(subject);
            return None;
        };

        let mut permanent = backoff::permanent(&error);
        let retry_delay = if permanent {
            None
        } else if error.downcast_ref::<backoff::StartWait>().is_some() {
            Some(backoff::start_again_in(self.start_waits.ended(subject)))
        } else {
            backoff::waiting(&error)
        };
        let retry = if permanent {
            self.backoff
                .park(subject, &park_state(want, phase, generation));
            Duration::ZERO
        } else if let Some(delay) = retry_delay {
            self.backoff.wait(subject, Instant::now(), delay)
        } else {
            let delay = self.backoff.failed(subject, Instant::now());
            if self.backoff.exhausted(subject) {
                self.backoff
                    .park(subject, &park_state(want, phase, generation));
                permanent = true;
                Duration::ZERO
            } else {
                delay
            }
        };
        let (event, reason) = backoff::journal_outcome(&error);
        self.store.record(json!({"event": event,
            "want": want, "phase": phase, "subject": subject,
            "retryAfterMs": retry.as_millis() as u64,
            "permanent": permanent, "parked": permanent,
            "error": reason.chars().take(300).collect::<String>()}));
        if backoff::awaiting_capacity(&error) && !self.start_waits.shown(subject, Instant::now()) {
            return None;
        }
        let retry_at = (!permanent).then(|| {
            (chrono::Utc::now()
                + chrono::Duration::from_std(retry).expect("bounded lifecycle backoff"))
            .to_rfc3339()
        });
        Some((backoff::failure_class(&error), retry_at))
    }

    /// Whether the environment's booted generation is still waiting for its agent.
    /// A changed desired state ends the wait and is converged at once.
    fn awaiting_boot(&mut self, env: &Value, subject: &str) -> bool {
        let key = if env["kind"] == "workspace" {
            workspace_key(subject)
        } else {
            subject.to_owned()
        };
        let Some(booting) = self.booting.get(&key) else {
            return false;
        };
        if env["want"] == "run"
            && matches!(env["phase"].as_str(), Some("starting" | "active"))
            && env["generation"].as_i64() == Some(booting.ready.generation())
        {
            return true;
        }
        if let Some(booting) = self.booting.remove(&key) {
            booting.cancel();
        }
        false
    }

    /// Waits for a booted generation's agent off the convergence loop.
    fn await_ready(&mut self, key: &str, port: u16, ready: Ready, hold: Option<drain::BootHold>) {
        self.await_ready_after(key, port, ready, Duration::ZERO, hold);
    }

    /// Waits for a booted generation's agent, starting after `delay`. A probe that
    /// fails while the gateway or Access declines the tunnel's connections is marked
    /// as that refusal, so it never counts against the sandbox. `hold` keeps a stop
    /// of the owner waiting until the probe task ends.
    fn await_ready_after(
        &mut self,
        key: &str,
        port: u16,
        ready: Ready,
        delay: Duration,
        hold: Option<drain::BootHold>,
    ) {
        if let Some(previous) = self.booting.remove(key) {
            previous.cancel();
        }
        let record = self.store.records.get(key).cloned();
        let reservation = record
            .as_ref()
            .map(|record| self.routes.reserve(&record.name, ready.booted().1));
        let publication = readiness::Publication {
            record,
            ready: ready.clone(),
            placement: self.placement.clone(),
            http: self.http.clone(),
            identity: self.config.identity.clone(),
            system_url: self.config.system_url.clone(),
            reservation: reservation.clone(),
        };
        let http = self.http.clone();
        let refused = self.refused.get(key).cloned().unwrap_or_default();
        let probe = tokio::spawn(async move {
            // Released when the wait ends, the publication included, or is aborted.
            let _hold = hold;
            tokio::time::sleep(delay).await;
            // An agent that stopped never serves: end the wait with its cause (13 Nov
            // 2026: an agent that exited 16 s into its start was waited on for 148 s).
            let answered = tokio::select! {
                answered = boot::healthy(&http, port, boot::READY_WITHIN) => answered,
                report = publication.stopped() => {
                    return Err(boot::AgentStopped::from_report(&report).into());
                }
            };
            answered.map_err(|error| {
                if refused.get() {
                    error.context(crate::openshell::rpc::CallerRefused)
                } else {
                    error.context(tonic::Status::deadline_exceeded(
                        "agent readiness wait elapsed",
                    ))
                }
            })?;
            Ok(publication.run().await)
        });
        self.booting.insert(
            key.to_owned(),
            Booting {
                probe,
                ready,
                reservation,
            },
        );
    }

    /// Reports each booted generation whose readiness wait has ended.
    async fn settle_boots(&mut self) {
        let finished: Vec<String> = self
            .booting
            .iter()
            .filter(|(_, booting)| booting.probe.is_finished())
            .map(|(key, _)| key.clone())
            .collect();
        for key in finished {
            let Some(Booting { probe, ready, .. }) = self.booting.remove(&key) else {
                continue;
            };
            let subject = ready.subject().to_owned();
            let generation = json!(ready.generation());
            let readiness = match probe.await {
                Ok(Ok(outcome)) => self.settle_publication(&ready, outcome).await,
                Ok(Err(error))
                    if backoff::refused_by_caller(&error) || backoff::permanent(&error) =>
                {
                    Readiness::Again(error)
                }
                Ok(Err(error)) => {
                    // A refused boot never arms a wait, so it never reaches this count.
                    match self.store.get(&key).cloned() {
                        Ok(record) => {
                            let reason = error.downcast_ref::<boot::AgentStopped>().map_or_else(
                                || "the agent did not answer within the readiness wait".to_owned(),
                                ToString::to_string,
                            );
                            self.lose(&key, &record, ready.generation(), &reason, Loss::Counted)
                                .await;
                        }
                        Err(missing) => self.store.record(json!({"event": "loss_unrecorded",
                            "subject": key, "error": format!("{missing:#}")})),
                    }
                    Readiness::Settled(Err(error))
                }
                Err(error) => Readiness::Settled(Err(error.into())),
            };
            let (result, again) = match readiness {
                Readiness::Settled(result) => (result, false),
                Readiness::Again(error) => (Err(error), true),
            };
            let failure = self.settled(
                &subject,
                &json!("run"),
                &json!("starting"),
                &generation,
                result,
            );
            if matches!(ready, Ready::Workspace { .. })
                && let Some((class, retry_at)) = failure
            {
                self.queue_workspace_start_failure(
                    &subject,
                    &json!("starting"),
                    &generation,
                    class,
                    retry_at,
                );
            }
            if again
                && !self.backoff.parked(
                    &subject,
                    &park_state(&json!("run"), &json!("starting"), &generation),
                )
                && let Ok(record) = self.store.get(&key)
            {
                let delay = self.backoff.retry_in(&subject, Instant::now());
                let port = record.port;
                self.await_ready_after(&key, port, ready, delay, None);
            }
        }
    }

    /// Applies local accounting and recovery after the independent publication.
    async fn settle_publication(
        &mut self,
        ready: &Ready,
        outcome: readiness::Outcome,
    ) -> Readiness {
        let key = ready.key();
        let generation = ready.generation();
        match outcome {
            readiness::Outcome::Published(elapsed) => {
                self.exec_failing_since.remove(&key);
                Readiness::Settled(self.finish_ready(ready, elapsed).await)
            }
            readiness::Outcome::PublishFailed(error) => {
                self.exec_failing_since.remove(&key);
                Readiness::Settled(Err(error))
            }
            readiness::Outcome::Rejected(error) => Readiness::Settled(Err(error)),
            readiness::Outcome::CommandFailed(error) => match self.store.get(&key).cloned() {
                Ok(record) => self.command_failed(&key, &record, generation, error).await,
                Err(missing) => Readiness::Settled(Err(missing)),
            },
            readiness::Outcome::StaleBinding(served) => {
                let (sandbox, binding) = ready.booted();
                let (record, authority) = match self
                    .store
                    .get(&key)
                    .cloned()
                    .and_then(|record| Ok((record, self.authority(&key)?)))
                {
                    Ok(found) => found,
                    Err(error) => return Readiness::Settled(Err(error)),
                };
                if let Err(error) = self
                    .placement
                    .exec(
                        &authority,
                        &record.name,
                        sandbox,
                        vec!["/bin/rm".into(), "-rf".into(), BOOT.into()],
                        Vec::new(),
                    )
                    .await
                {
                    return self
                        .command_failed(
                            &key,
                            &record,
                            generation,
                            error.context("clearing the unconsumed boot"),
                        )
                        .await;
                }
                let reason = format!(
                    "the agent serves binding {} of generation {}, not this boot's {binding}",
                    served.binding_id, served.generation
                );
                self.lose(&key, &record, generation, &reason, Loss::Uncounted)
                    .await;
                Readiness::Settled(Err(anyhow::anyhow!("generation {generation}: {reason}")))
            }
        }
    }

    /// Journals a published boot and retires replaced containers on the owner loop.
    async fn finish_ready(&mut self, ready: &Ready, elapsed: Duration) -> Result<()> {
        match ready {
            Ready::Thread {
                thread,
                sandbox,
                generation,
                binding,
                ..
            } => {
                let name = self.store.get(thread)?.name.clone();
                self.store.record(json!({"event":"ready", "threadId":thread,
                    "sandboxName":name, "sandboxId":sandbox, "generation":generation,
                    "bindingId":binding, "seconds":elapsed.as_secs_f64()}));
            }
            Ready::Workspace {
                project,
                sandbox,
                generation,
                binding,
                ..
            } => {
                let key = workspace_key(project);
                let name = self.store.get(&key)?.name.clone();
                self.store
                    .record(json!({"event":"workspace_ready", "projectId":project,
                    "sandboxName":name, "sandboxId":sandbox, "generation":generation,
                    "bindingId":binding, "seconds":elapsed.as_secs_f64()}));
                if self.store.get(&key)?.agent_update {
                    self.store.update(&key, |record| Record {
                        agent_update: false,
                        ..record
                    })?;
                }
                self.delete_replaced(&key).await;
            }
        }
        Ok(())
    }

    /// One of the owner's commands for a booted generation failed. Until `exec_failed`
    /// reports the loss, the generation keeps waiting.
    async fn command_failed(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
        error: anyhow::Error,
    ) -> Readiness {
        if self.exec_failed(key, record, generation, &error).await {
            Readiness::Settled(Err(error))
        } else {
            Readiness::Again(error)
        }
    }

    /// System's authority is the source for records that predate placement authority.
    fn adopt_environment_authority(&mut self, env: &Value, key: &str) -> Result<()> {
        if self
            .store
            .records
            .get(key)
            .is_some_and(|record| record.authority.is_none())
        {
            let authority = if env["kind"] == "workspace" {
                workspace_authority(env, crate::openshell::runtime::Runtime::Docker)?
            } else {
                thread_authority(env, crate::openshell::runtime::Runtime::Docker)?
            };
            self.store.update(key, |record| Record {
                authority: Some(authority),
                ..record
            })?;
        }
        Ok(())
    }

    /// Moves one environment toward System's desired state (ADR 0010). A phase
    /// that needs a new generation acts at once; a serving one is checked against
    /// the provider on its schedule, and a loss is reported for System to fence.
    async fn converge(&mut self, env: &Value) -> Result<()> {
        let subject = if env["kind"] == "workspace" {
            env["projectId"].as_str().map(workspace_key)
        } else {
            env["threadId"].as_str().map(str::to_owned)
        };
        if subject
            .as_ref()
            .and_then(|key| self.store.records.get(key))
            .and_then(|record| record.proof_rotation.as_ref())
            .is_some_and(|intent| !intent.complete())
        {
            anyhow::bail!("proof rotation is pending; resume its explicit maintenance request");
        }
        let workspace = env["kind"] == "workspace";
        let key = if workspace {
            workspace_key(text(env, "projectId")?)
        } else {
            text(env, "threadId")?.to_owned()
        };
        if let Some(ended) = self.settle_ending(&key, env).await {
            return ended;
        }
        if self.settle_promotion(env, &key).await? {
            return Ok(());
        }
        if !workspace
            && self.replaced_stops.contains_key(&key)
            && let Err(error) = self.stop_replaced_workspace_compute(&key).await
        {
            self.store.record(json!({"event":"docker_source_stop_pending","subject":key,"error":error.to_string()}));
        }
        if workspace
            && let Some(record) = self.store.records.get(&key)
            && record.sandbox_id.as_deref().is_some_and(|id| {
                record
                    .replaced
                    .iter()
                    .any(|old| old["sandboxId"].as_str() == Some(id))
            })
        {
            bail!("retained predecessor is still the current workspace");
        }
        if self.settle_provider_refresh(env, &key).await? {
            return Ok(());
        }
        self.adopt_environment_authority(env, &key)?;
        if env["kind"] == "thread" {
            self.delivery
                .insert(key.clone(), delivery::size::Delivery::of(env));
        }
        if self.workspace_steps.contains_key(&key) {
            return self.advance_workspace_step(env).await;
        }
        self.reconcile_prior_cleanup(&key).await?;
        // A declined boot is resumed only while System still holds it as starting.
        if env["phase"] != "starting" || want(env)? != Want::Run {
            self.refused_boots.remove(&key);
        }
        let (want, phase) = (want(env)?, text(env, "phase")?);
        // Every arm below that starts a generation, thread or workspace.
        if want == Want::Run
            && matches!(phase, "requested" | "suspended" | "lost")
            && self.defer_start(&key, env)
        {
            return Ok(());
        }
        match (want, workspace, phase) {
            (Want::Retire, false, _) => self.retire_thread(env).await,
            (Want::Run, false, "requested" | "suspended" | "lost") => {
                self.log_start(&key, env);
                self.recover(env).await.map_err(backoff::limit_is_a_wait)
            }
            (Want::Run, true, "requested" | "lost") => self.provision_workspace(env).await,
            (Want::Run, true, "suspended") => self.wake_workspace(env).await,
            (Want::Run, _, "starting") if !self.booting.contains_key(&key) => {
                let generation = env["generation"].as_i64().context("generation")?;
                match self.resume_refused_boot(&key, generation).await {
                    Some(resumed) => resumed,
                    None if self.adopt_served_boot(&key, generation).await => Ok(()),
                    None => self.report_unbooted(&key, generation).await,
                }
            }
            (Want::Run, _, _) => {
                let generation = env["generation"].as_i64().context("generation")?;
                // Studio asked it to stop: ask its agent turn to end first.
                if !workspace && phase == "suspend_requested" {
                    self.wind_down(&key, env).await;
                }
                if !self
                    .next_check
                    .get(&key)
                    .is_some_and(|at| Instant::now() < *at)
                    && self.store.records.contains_key(&key)
                    && self.poll_docker(&key, env).await?
                {
                    return Ok(());
                }
                if self.upgrade_quiet_workspace(&key, env, generation).await {
                    return Ok(());
                }
                let revision = providers::revision(env);
                let providers_changed = providers::bindings_changed(env)
                    || revision.as_ref().is_some_and(|revision| {
                        self.checked_provider_bindings.get(&key) != Some(revision)
                    });
                // The desired provider state a failing refresh is paced on.
                let desired = providers::desired_revision(env);
                let quiet = self.quiet(&key);
                let checked = self
                    .check(&key, generation, quiet, env["applicationRevision"].as_str())
                    .await;
                // A revision Studio reports unapplied, such as a first checkout's
                // repository access, which the agent waits on. When this generation
                // served at its last check, it needs no new check: refresh it now. It
                // costs no access lookup until it changes, as a refresh that this
                // owner finished is not repeated and a failing one is paced.
                let unapplied = providers::bindings_changed(env)
                    && self.served.get(&key) == Some(&generation)
                    && revision.as_ref().is_some_and(|revision| {
                        self.checked_provider_bindings.get(&key) != Some(revision)
                    });
                if (checked || unapplied)
                    && providers_changed
                    && self.provider_refreshes.due(&key, &desired, Instant::now())
                {
                    self.begin_provider_refresh(env, &key, revision, desired)?;
                }
                Ok(())
            }
            (Want::Stop, false, "quiesced" | "suspending") => self.stop_thread(env).await,
            (Want::Stop, true, "idle" | "stopping") => self.stop_workspace(env).await,
            // Stopped as System wants. Still release credentials the thread no
            // longer wants; a retained sandbox otherwise blocks disconnect.
            (Want::Stop, false, _) => {
                self.release_stopped_providers(env, &key).await?;
                self.next_check.remove(&key);
                self.served.remove(&key);
                Ok(())
            }
            // A stopped team workspace too: a provider Studio revoked stays attached
            // otherwise, and its deletion waits on this sandbox for ever.
            (Want::Stop, true, _) => {
                self.release_stopped_providers(env, &key).await?;
                self.next_check.remove(&key);
                self.served.remove(&key);
                Ok(())
            }
            (Want::Retire, true, _) => {
                self.next_check.remove(&key);
                self.served.remove(&key);
                Ok(())
            }
        }
    }

    /// The lowest port from `base` not held by any record.
    fn free_port(&self, base: u16) -> Result<u16> {
        let used: Vec<u16> = self
            .store
            .records
            .values()
            .flat_map(|r| [Some(r.port), r.relay_port])
            .flatten()
            .collect();
        (base..=u16::MAX)
            .find(|port| !used.contains(port))
            .with_context(|| format!("no free owner port from {base}"))
    }

    /// Brings up a thread's next generation: the first one, a wake, or a
    /// replacement. The recorded sandbox is reused while it exists, so its files
    /// survive; otherwise a new sandbox is created. System fences every
    /// generation, so a stale or concurrent owner cannot activate.
    async fn recover(&mut self, env: &Value) -> Result<()> {
        let thread = text(env, "threadId")?;
        if let Some(record) = self
            .store
            .records
            .get(thread)
            .filter(|record| record.promotion.is_some())
            .cloned()
        {
            let idle = !self.promotions.contains_key(thread);
            if let Some(cause) = self.move_exhausted(thread, &record).filter(|_| idle) {
                // A move to Docker that keeps failing is made by a replacement instead.
                self.give_up_move(thread, &record, &cause).await?;
            } else if idle && self.move_waited_out(&record).await? {
                // No machine took its target: the thread goes on in the sandbox it has.
                self.end_waiting_move(thread, &record).await?;
            } else {
                return self.promote(env).await;
            }
        }
        let generation = env["generation"].as_i64().context("generation")? + 1;
        self.reconcile_thread_launch(thread).await?;
        if let Some(prior) = self.store.records.get(thread).cloned()
            && let Some(sandbox) = prior.sandbox_id.clone()
        {
            let presence = if prior.pending_deletion.is_some() {
                Presence::Deleting
            } else {
                self.presence(&prior).await
            };
            let running = matches!(presence, Presence::Ready);
            self.note_presence_disk(thread, &presence);
            // A sandbox that waits for a node, a first launch or a suspended thread's wake,
            // is left alone for as long as that lasts (`delivery/start_wait.rs`). Restarting
            // it instead deleted it while it provisioned (Test Instance 2, 14 Nov 2026: eight
            // sandboxes in 85 s while the scheduler made room for the first), and a wake lost
            // the files `recover` keeps.
            if matches!(presence, Presence::Unschedulable | Presence::DiskLost)
                && let Some(wait) = self.thread_start_wait(thread, &prior, &presence)
            {
                return Err(wait);
            }
            if presence == Presence::Asleep {
                self.start_asleep(thread, &prior, &sandbox).await?;
                self.store
                    .record(json!({"event": "restarted", "threadId": thread,
                    "sandboxId": sandbox, "generation": generation, "reboot": false}));
                return self.restart_thread(env, &sandbox, generation).await;
            }
            // No node took it a moment ago. Either its start is being put to sleep, for about
            // 30 s in which the provider names no cause, or a node just took it. It is only
            // looked at: a stop is refused, and a refused start would count as a failed one,
            // of which a long wait may collect enough to park the thread.
            if matches!(presence, Presence::Starting(_))
                && self.start_waits.falls_asleep(thread, Instant::now())
            {
                return Err(backoff::falling_asleep());
            }
            // Its node came: it runs, and its entry still waits for a boot. A reboot would
            // give the node up again.
            let placed = running && self.unschedulable_since.contains_key(thread);
            // One a node took is waited for as a workspace's launch is (`resume_launch`),
            // until its startup window closes. A start that already ended late is only
            // looked at: this wait holds up every other environment.
            let starting = matches!(presence, Presence::Starting(_))
                && self.losses(thread) == 0
                && self.start_waits.ended(thread) == 0;
            if placed || starting {
                let expired = starting && self.not_serving_window(thread, false).1;
                if !expired {
                    if starting {
                        let authority = self.authority(thread)?;
                        self.resume_launch(thread, &authority, &prior.name, &sandbox, false)
                            .await?;
                    }
                    self.forget_refusals(thread);
                    self.close_windows(thread);
                    self.unforward(thread).await;
                    self.store
                        .record(json!({"event": "launch_resumed", "threadId": thread,
                        "sandboxId": sandbox, "generation": generation}));
                    return self.restart_thread(env, &sandbox, generation).await;
                }
            }
            // The paths below take the sandbox over: a window a launch's wait left
            // open must not shorten the startup window of the boot they begin. An
            // unanswered lookup takes nothing over and keeps the window.
            // One still starting may turn out to be `placed` at a later look.
            match presence {
                Presence::Unknown(_) => {}
                Presence::Starting(_) => {
                    self.starting_since.remove(thread);
                }
                _ => self.close_windows(thread),
            }
            match presence {
                Presence::Ready | Presence::Stopped => {
                    self.unforward(thread).await;
                    let authority = self.authority(thread)?;
                    // A sandbox that could not copy itself to Docker is replaced on Docker.
                    let mode = if prior.docker_wanted && !self.with_docker(thread, &authority) {
                        InPlace::Replace
                    } else {
                        self.in_place(thread, running)
                    };
                    if mode == InPlace::Replace {
                        // Repeatedly lost while the provider reports it: replace.
                        self.store
                            .record(json!({"event": "replacing_lost", "threadId": thread,
                            "sandboxId": sandbox, "generation": generation,
                            "dockerWanted": prior.docker_wanted}));
                        self.placement
                            .delete(&authority, &prior.name, &sandbox)
                            .await?;
                    } else {
                        let started = async {
                            if mode == InPlace::Reboot {
                                self.placement
                                    .stop(&authority, &prior.name, &sandbox)
                                    .await?;
                            }
                            placement::start(
                                self.placement.as_ref(),
                                &authority,
                                &prior.name,
                                &sandbox,
                            )
                            .await
                        }
                        .await;
                        match started {
                            Ok(()) => {
                                self.forget_refusals(thread);
                                self.store
                                    .record(json!({"event": "restarted", "threadId": thread,
                                    "sandboxId": sandbox, "generation": generation,
                                    "reboot": mode == InPlace::Reboot}));
                                return self.restart_thread(env, &sandbox, generation).await;
                            }
                            Err(error) => {
                                self.replace_unstartable(thread, &authority, &prior, error)
                                    .await?;
                            }
                        }
                    }
                }
                Presence::Deleting => {
                    let authority = self.authority(thread)?;
                    self.delete_before_reallocation(thread, &authority, &prior.name, &sandbox)
                        .await?;
                }
                Presence::Quota => return Err(capacity::disk_wait()),
                Presence::Unknown(error) => bail!("provider presence unknown: {error}"),
                Presence::Asleep => bail!("the sandbox's start sleeps; retrying"),
                // Stuck in another phase: a provider restart keeps its files. One that does
                // not come back is deleted (its key is already revoked), unless it only
                // waits to start (`thread_start_wait`). The gateway refuses to stop one that
                // is starting; its own start deadline ends that phase.
                Presence::Starting(_)
                | Presence::Unschedulable
                | Presence::DiskLost
                | Presence::Failed(_) => {
                    let disk_gone = matches!(presence, Presence::DiskLost);
                    self.unforward(thread).await;
                    let authority = self.authority(thread)?;
                    let restarted = async {
                        self.placement
                            .stop(&authority, &prior.name, &sandbox)
                            .await?;
                        self.placement
                            .start(&authority, &prior.name, &sandbox)
                            .await
                    }
                    .await;
                    match restarted {
                        Ok(()) => {
                            self.forget_refusals(thread);
                            self.close_windows(thread);
                            if disk_gone {
                                self.store.update(thread, |r| Record {
                                    disk_unsure: true,
                                    ..r
                                })?;
                            }
                            self.store
                                .record(json!({"event": "restarted", "threadId": thread,
                                "sandboxId": sandbox, "generation": generation,
                                "reboot": true}));
                            return self.restart_thread(env, &sandbox, generation).await;
                        }
                        Err(error) => {
                            self.store.record(json!({"event": "restart_failed", "threadId": thread,
                                "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                            // Delete only what the provider confirms is still stuck: an
                            // unanswered or refused restart (for example a 429 or a limit)
                            // is retried instead, and so is one that waits to start.
                            if backoff::refused_by_caller(&error) {
                                return Err(error);
                            }
                            let presence = self.presence(&prior).await;
                            if let Some(wait) = self.thread_start_wait(thread, &prior, &presence) {
                                return Err(wait);
                            }
                            self.forget_refusals(thread);
                            match presence {
                                Presence::Starting(_)
                                | Presence::Unschedulable
                                | Presence::DiskLost
                                | Presence::Failed(_) => {
                                    // A provider that refuses to delete a stuck sandbox
                                    // (for example a pending driver operation) must not
                                    // block recovery: its key is revoked, and the
                                    // replacement below uses a new name. The leftover
                                    // stays in `replaced` for later cleanup.
                                    if let Err(error) = self
                                        .placement
                                        .delete(&authority, &prior.name, &sandbox)
                                        .await
                                    {
                                        self.store.record(json!({"event": "delete_blocked", "threadId": thread,
                                            "sandboxId": sandbox,
                                            "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                                    }
                                }
                                Presence::Missing(_) => {}
                                other => bail!("restart unsettled ({other:?}); retrying"),
                            }
                        }
                    }
                }
                Presence::Missing(_) => {}
            }
        }
        let prior = self.store.records.get(thread).cloned();
        let authority = self.replacement_authority(env, prior.as_ref())?;
        self.unforward(thread).await;
        let record = match &prior {
            // An unrecorded launch is retried under its journaled name.
            Some(prior) if prior.sandbox_id.is_none() => prior.clone(),
            Some(prior) => Record {
                name: cleanup::next_name(&prior.name, generation)?,
                creation_request_id: Some(uuid::Uuid::new_v4().to_string()),
                port: prior.port,
                relay_port: prior.relay_port,
                workspace_id: prior.workspace_id.clone(),
                member_id: Some(authority.actor.clone()),
                authority: Some(authority),
                replaced: prior
                    .replaced
                    .iter()
                    .cloned()
                    .chain([serde_json::to_value(Record {
                        replaced: vec![],
                        ..prior.clone()
                    })?])
                    .collect(),
                ..Record::default()
            },
            // Later generations never reuse the first name a leftover may still hold.
            None => Record {
                name: if generation == 1 {
                    format!("tm-{}", compact(thread))
                } else {
                    format!("tm-{}-{generation}", compact(thread))
                },
                creation_request_id: Some(uuid::Uuid::new_v4().to_string()),
                port: self.free_port(self.config.first_port)?,
                workspace_id: Some(text(env, "workspaceId")?.to_owned()),
                member_id: Some(authority.actor.clone()),
                authority: Some(authority),
                ..Record::default()
            },
        };
        self.store.put(thread, record.clone())?;
        let sandbox = self.create_thread_sandbox(thread, &record, env).await?;
        if let Some(lost) = prior.and_then(|p| p.sandbox_id) {
            self.store
                .record(json!({"event": "replaced", "threadId": thread,
                "lostSandboxId": lost, "sandboxId": sandbox, "generation": generation}));
        }
        self.start_thread(thread, &sandbox, generation).await
    }

    /// Boots the thread's next generation in the sandbox it already has.
    async fn restart_thread(&mut self, env: &Value, sandbox: &str, generation: i64) -> Result<()> {
        let thread = text(env, "threadId")?;
        if let Some(connections) = self.changed_while_asleep(env, thread) {
            let name = &self.store.get(thread)?.name;
            connections
                .attach_before_boot(
                    self.placement.as_ref(),
                    &self.authority(thread)?,
                    name,
                    sandbox,
                )
                .await;
        }
        self.start_thread(thread, sandbox, generation).await
    }

    fn installation_model_provider(&self, work: &Value) -> Option<String> {
        use crate::execution::ModelProvider;
        let slot = crate::execution::ExecutionConfig::from_env()
            .ok()
            .map(|config| match config.provider {
                ModelProvider::Vertex => "gcp",
                ModelProvider::Bedrock => "bedrock",
                ModelProvider::OpenRouter => "openrouter",
                ModelProvider::Tuara => "tuara",
                ModelProvider::OpenAi => "openai",
                ModelProvider::Anthropic => "anthropic",
                ModelProvider::ChatGpt => "codex",
            });
        if slot.is_some_and(|slot| work["providerSlots"][slot].is_string()) {
            None
        } else {
            self.model_provider()
        }
    }

    /// Resumes the wait for a sandbox this owner launched that has not served yet,
    /// keeping its name and disk: one that waits for a node is looked at again
    /// (`backoff::no_capacity`), one a node took is waited on until it is ready. A
    /// provisioning sandbox refuses a stop, and a replacement only queues behind it
    /// for the same node.
    async fn resume_launch(
        &mut self,
        key: &str,
        authority: &Authority,
        name: &str,
        id: &str,
        unschedulable: bool,
    ) -> Result<()> {
        if unschedulable {
            self.store.update(key, |r| Record {
                sandbox_id: Some(id.to_owned()),
                ..r
            })?;
            return Err(backoff::no_capacity("OpenShell placement returned"));
        }
        self.placement.start(authority, name, id).await
    }

    /// Every provider a thread or workspace environment keeps attached. Creation,
    /// promotion and a provider refresh use the same set, so a refresh never detaches
    /// the member's subscription or the thread's source (GitHub, Our Git) providers.
    /// A Docker (Kata) environment reaches GitHub only with the member's own GitHub
    /// App user token ([`docker_github_providers`]).
    fn environment_providers(
        &self,
        work: &Value,
        workspace: bool,
        authority: &Authority,
    ) -> Vec<String> {
        let installation = self.installation_model_provider(work);
        let selected = self.selected_model_providers(work);
        if workspace {
            return installation.into_iter().chain(selected).collect();
        }
        let member = format!("claude-sub-{}", compact(&authority.actor));
        let subscribed = work["claudeSubscription"].as_bool() == Some(true);
        docker_github_providers(
            authority.runtime,
            thread_providers(
                installation,
                selected,
                subscribed.then_some(member.as_str()),
                work,
            ),
        )
    }

    fn selected_model_providers(&self, work: &Value) -> Vec<String> {
        work["modelProviders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    /// The gateway refuses to replay a create whose earlier admission never succeeded
    /// (`FailedPrecondition`), so retrying that request identity can never place the
    /// sandbox. Give the next retry a fresh identity; the sandbox name is unchanged, so
    /// the gateway still admits at most one sandbox and a late success reconciles by name.
    fn renew_refused_creation<T>(&mut self, key: &str, created: Result<T>) -> Result<T> {
        let error = match created {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        if refused_replay(&error)
            || error.downcast_ref::<capacity::Full>() == Some(&capacity::Full::Create)
        {
            self.store.update(key, |r| Record {
                creation_request_id: Some(uuid::Uuid::new_v4().to_string()),
                ..r
            })?;
            self.store
                .record(json!({"event": "creation_request_renewed", "subject": key}));
        }
        Err(error)
    }

    /// Places an activated generation's boot and waits for its agent off the loop,
    /// holding a stop of the owner until that wait ends (`hold`). A boot the gateway
    /// or Access declined is kept for `resume_refused_boot`, without the hold.
    async fn boot_and_await(
        &mut self,
        key: &str,
        binding: boot::Binding,
        activation: Value,
        ready: Ready,
        since: Instant,
        hold: drain::BootHold,
    ) -> Result<()> {
        if let Err(error) = self.boot(key, &binding, &activation).await {
            // Neither answer is about the sandbox. Studio answers 401 for any token it
            // cannot verify, as while its issuer is unreachable; each placement call
            // presents the owner's current token, so an expired one is replaced.
            if backoff::refused_by_caller(&error)
                || crate::openshell::rpc::identity_not_accepted(&error)
            {
                self.refused_boots.insert(
                    key.to_owned(),
                    RefusedBoot {
                        binding,
                        activation,
                        ready,
                        since,
                    },
                );
            }
            return Err(error);
        }
        // The boot read the grant again. If it changed since this generation was
        // activated, System recorded a revision this generation did not boot with: it
        // must not be kept for it. A boot placed again reads the grant again too.
        let record = self.store.get(key)?.clone();
        if record.execution_revision.is_some()
            && Some(boot::Grant::read(&self.config.root)?.sha256.as_str())
                != record.execution_sha256.as_deref()
        {
            self.store.update(key, |r| Record {
                execution_revision: None,
                ..r
            })?;
        }
        self.start_relay(key, &binding.binding_id, ready.generation())?;
        self.await_ready(key, record.port, ready, Some(hold));
        Ok(())
    }

    /// Places again the boot of a starting generation that the gateway or Access
    /// declined, within STARTUP_WINDOW of the first refusal. `None` when this process
    /// holds no such boot for exactly this generation, sandbox and binding.
    ///
    /// Placing a boot twice is safe. Every file is written whole under its name, the
    /// ready marker last; a launcher that already consumed the boot runs this
    /// generation's agent, and readiness is published only for the binding the agent
    /// serves (`readiness::Publication`).
    async fn resume_refused_boot(&mut self, key: &str, generation: i64) -> Option<Result<()>> {
        let refused = self.refused_boots.remove(key)?;
        let (sandbox, binding) = refused.ready.booted();
        let current = self.store.records.get(key).is_some_and(|record| {
            record.generation == Some(generation)
                && refused.ready.generation() == generation
                && record.sandbox_id.as_deref() == Some(sandbox)
                && record.binding_id.as_deref() == Some(binding)
        });
        if !current || refused.since.elapsed() >= STARTUP_WINDOW {
            return None;
        }
        self.store
            .record(json!({"event": "boot_resumed", "subject": key, "generation": generation}));
        let RefusedBoot {
            binding,
            activation,
            ready,
            since,
        } = refused;
        Some(
            self.boot_and_await(
                key,
                binding,
                activation,
                ready,
                since,
                self.drain.hold_boot(),
            )
            .await,
        )
    }

    async fn boot(&mut self, key: &str, binding: &boot::Binding, activation: &Value) -> Result<()> {
        let record = self.store.get(key)?.clone();
        let authority = self.authority(key)?;
        let (name, id) = (
            record.name.as_str(),
            record.sandbox_id.as_deref().unwrap_or(binding.sandbox_id()),
        );
        let mut steps = step_timing::Steps::new("boot", key);
        // Maintenance retains this exact disk; recovery inputs belong only to a
        // replacement. In particular, do not prepare checkouts over existing work.
        let mut boot_activation = activation.clone();
        if record
            .proof_rotation
            .as_ref()
            .is_some_and(|intent| !intent.complete())
        {
            boot_activation["restoreRepositories"] = json!([]);
        }
        let files = if let Some(intent) = record
            .proof_rotation
            .as_ref()
            .filter(|intent| !intent.complete())
        {
            let execution = std::fs::read(self.config.root.join("execution.json"))?;
            intent.verify_execution(&execution)?;
            boot::prepare_with_execution(&self.config, binding, &boot_activation, &execution)?
        } else {
            boot::prepare(&self.config, binding, &boot_activation)?
        };
        {
            use std::io::Write;
            let mut environment = std::fs::OpenOptions::new()
                .append(true)
                .open(files.path("minion.env"))?;
            writeln!(
                environment,
                "SYSTEM_AGENT_SANDBOX_RUNTIME='{}'",
                authority.runtime.as_str()
            )?;
            environment.sync_all()?;
        }
        steps.mark("prepare_files");
        // Every start runs the installed release's agent: place it (or confirm the one
        // already there) before any boot file, so the delivered entry consumes this boot.
        let delivered = agent_bundle::deliver(
            self.placement.as_ref(),
            self.config.sandbox_agent.as_ref(),
            &authority,
            name,
            id,
        )
        .await?
        .then(|| {
            self.config
                .sandbox_agent
                .as_ref()
                .map(|agent| agent.digest.clone())
        })
        .flatten();
        steps.mark("deliver_agent");
        if let Some(digest) = &delivered {
            self.store
                .record(json!({"event": "agent_delivered", "subject": key,
                "sandboxId": id, "generation": binding.generation(), "agentDigest": digest}));
        }
        self.store.update(key, |r| Record {
            agent_update: r.agent_update
                || (r.kind.as_deref() == Some("workspace")
                    && r.agent_digest.is_some()
                    && delivered.is_some()
                    && delivered != r.agent_digest),
            agent_digest: delivered,
            agent_behind_since: None,
            // From here an agent can run in it, whatever becomes of this boot.
            never_started: false,
            ..r
        })?;
        // binding.json is uploaded first and the ready marker (its generation) last: the
        // entry consumes a boot once they agree, and discards one that already agrees
        // when it starts, an earlier generation's upload no entry consumed.
        let (ready, rest) = files.names().split_last().context("boot files")?;
        for file in rest {
            let remote = format!("{BOOT}/{file}");
            self.placement
                .upload(&authority, name, id, &files.path(file), &remote)
                .await?;
            steps.mark(&format!("upload_{file}"));
        }
        // A replacement sandbox continues the thread's code from its last checkpoint.
        if let Some(thread) = binding.thread_id()
            && record
                .proof_rotation
                .as_ref()
                .is_none_or(|intent| intent.complete())
            && record.retained.get("workspaceTransferred") != Some(&Value::Bool(true))
        {
            self.place_code_checkpoint(thread, &authority, name, id, &files, activation)
                .await?;
        }
        steps.mark("code_checkpoint");
        // Every sandbox learns what docker does there; Chief's workspace hears "off".
        self.place_docker_gate(key, &authority, name, id).await?;
        steps.mark("docker_gate");
        if let Some(thread) = binding.thread_id() {
            self.place_previews(thread, &authority, name, id, &files, activation)
                .await?;
        }
        steps.mark("previews");
        // A delivery sandbox starts with its knowledge at its delegation's bound revision
        // (ADR 0008): the thread's guidance, an index of every other document and the
        // revision. It fetches the rest on demand; there is no whole-tree copy.
        if let Some(thread) = binding.thread_id() {
            let bundle = self
                // `accepts` is for a Studio from before phase 4 of decision 23d01bb1, which
                // otherwise sent the whole tree; a current Studio sends every owner this start.
                .api(json!({"action": "thread_knowledge", "threadId": thread, "accepts": "index"}))
                .await?;
            steps.mark("knowledge_fetch");
            if boot::write_knowledge(&files, &bundle)? {
                self.placement
                    .upload_tree(
                        &authority,
                        name,
                        id,
                        &files.path("knowledge"),
                        &format!("{BOOT}/knowledge"),
                    )
                    .await?;
            }
        }
        steps.mark("knowledge_upload");
        // The thread's media, read-only at /sandbox/media. It never holds up a boot: a
        // Studio from before `thread_media` refuses it, and media are not the work.
        if let Some(thread) = binding.thread_id()
            && let Err(error) = self.place_media(thread, &authority, name, id, &files).await
        {
            tracing::warn!(thread, failure = %format!("{error:#}"), "The thread's media were not placed");
        }
        steps.mark("media");
        if let Some(thread) = binding.thread_id() {
            self.place_preparations(thread, &authority, name, id, &files)
                .await;
        }
        steps.mark("preparations");
        self.placement
            .upload(
                &authority,
                name,
                id,
                &files.path(ready),
                &format!("{BOOT}/{ready}"),
            )
            .await?;
        steps.mark("upload_ready");
        Ok(())
    }

    /// True when a serving workspace's generation cannot work under the current
    /// execution grant. `signed` is the application revision System signs for this
    /// generation (`applicationRevision` in its desired state): while it is the one the
    /// generation booted with, a changed revision or host Agent address does not end
    /// the generation.
    fn booted_under_other_grant(&self, record: &Record, signed: Option<&str>) -> bool {
        let scope = record
            .execution_scope_sha256
            .as_deref()
            .filter(|_| signed.is_some() && signed == record.execution_revision.as_deref());
        boot::Grant::read(&self.config.root)
            .is_ok_and(|current| current.replaces(record.execution_sha256.as_deref(), scope))
    }

    /// Whether this owner is stopping and so defers, and records, the start of `env`'s next
    /// generation, which the exit could cut: the next owner starts it from System's unchanged
    /// phase. `converge` asks before placing anything; `advance_workspace_step` asks after a
    /// placement step, so there only the boot is deferred.
    fn defer_start(&self, key: &str, env: &Value) -> bool {
        if !self.drain.is_stopping() {
            return false;
        }
        self.store
            .record(json!({"event": "start_deferred", "subject": key,
            "phase": env["phase"], "generation": env["generation"]}));
        true
    }

    /// Logs that the owner begins a thread's start and how long ago Studio was asked for it,
    /// once for each start: a new one follows on a new generation, while the time moves with
    /// every change of the thread's row. An older Studio does not say when that was. Whether
    /// it logged.
    fn log_start(&mut self, thread: &str, env: &Value) -> bool {
        let (Some(asked), Some(generation)) =
            (env["requestedAt"].as_str(), env["generation"].as_i64())
        else {
            return false;
        };
        let logged = self.starts_begun.insert(thread.to_owned(), generation);
        let new = logged != Some(generation);
        if new {
            step_timing::start_begins(thread, asked, chrono::Utc::now());
        }
        new
    }

    /// How recovery reuses the environment's recorded sandbox (see `InPlace::after`).
    fn in_place(&self, key: &str, running: bool) -> InPlace {
        InPlace::after(self.losses(key), running)
    }

    /// The losses counted against the environment's recorded sandbox; those counted
    /// against a sandbox it has since replaced are not its own.
    fn losses(&self, key: &str) -> u32 {
        let sandbox = self
            .store
            .records
            .get(key)
            .and_then(|record| record.sandbox_id.as_deref());
        self.counted_losses
            .get(key)
            .filter(|(counted, _)| Some(counted.as_str()) == sandbox)
            .map_or(0, |(_, losses)| *losses)
    }

    /// Checks one serving environment when it is due: every CHECK_INTERVAL while
    /// it serves, and after `recheck_pause` while it does not. The first check after
    /// an owner restart reopens its tunnels and routes.
    async fn check(
        &mut self,
        key: &str,
        generation: i64,
        quiet_seconds: Option<i64>,
        signed_revision: Option<&str>,
    ) -> bool {
        if self
            .next_check
            .get(key)
            .is_some_and(|at| Instant::now() < *at)
        {
            return false;
        }
        let serving = self
            .observe(key, generation, quiet_seconds, signed_revision)
            .await;
        let wait = if serving {
            self.idle_checks.remove(key);
            self.served.insert(key.to_owned(), generation);
            CHECK_INTERVAL
        } else {
            self.served.remove(key);
            let idle = self.idle_checks.entry(key.to_owned()).or_default();
            *idle = match *idle {
                (counted, checks) if counted == generation => (generation, checks + 1),
                _ => (generation, 1),
            };
            recheck_pause(idle.1)
        };
        let wait = if self
            .store
            .records
            .get(key)
            .and_then(|record| record.image_transcript_retry.as_ref())
            .is_some_and(|retry| {
                retry.generation == generation && retry.deadline > workspace::image::now()
            }) {
            wait.min(RECHECK_INTERVAL)
        } else {
            wait
        };
        self.next_check
            .insert(key.to_owned(), Instant::now() + wait);
        serving
    }

    async fn presence(&self, record: &Record) -> Presence {
        // A record from before placement authority names a sandbox this owner cannot
        // reach or serve (it was placed outside sandbox access). It is lost; System's
        // replacement carries the authority for the new environment.
        let Some(authority) = &record.authority else {
            return Presence::Missing("record predates placement authority");
        };
        let lookup = self
            .placement
            .sandbox(authority, &record.name)
            .await
            .map_err(|error| format!("{error:#}"));
        presence::classify(record.sandbox_id.as_deref(), lookup)
    }

    /// Compares one environment System wants serving with the provider; true when
    /// it serves. A sandbox that cannot serve is reported lost.
    /// The generation is System's: an owner that stopped mid-boot never recorded it.
    /// `quiet_seconds` is how long the team workspace has been quiet ([`workspace_quiet`]);
    /// `signed_revision` is the application revision Studio signs for its generation.
    async fn observe(
        &mut self,
        key: &str,
        generation: i64,
        quiet_seconds: Option<i64>,
        signed_revision: Option<&str>,
    ) -> bool {
        // No record (lost owner state, or another host): nothing here can serve it.
        let Some(record) = self.store.records.get(key).cloned() else {
            let reason = "the owner holds no record of this environment";
            self.lose(key, &Record::default(), generation, reason, Loss::Uncounted)
                .await;
            return false;
        };
        let observed = self.presence(&record).await;
        // An unanswered lookup says nothing about the sandbox: keep the windows. The
        // startup window opens once a node takes the sandbox.
        if !matches!(
            observed,
            Presence::Starting(_) | Presence::Failed(_) | Presence::Ready | Presence::Unknown(_)
        ) {
            self.starting_since.remove(key);
        }
        if !matches!(
            observed,
            Presence::Unschedulable | Presence::Asleep | Presence::DiskLost | Presence::Unknown(_)
        ) {
            self.unschedulable_since.remove(key);
        }
        match observed {
            Presence::Deleting => {
                let reason = "provider is deleting the sandbox";
                self.lose(key, &record, generation, reason, Loss::Uncounted)
                    .await;
                false
            }
            Presence::Missing(reason) => {
                self.lose(key, &record, generation, reason, Loss::Uncounted)
                    .await;
                false
            }
            Presence::Unknown(error) => {
                self.store
                    .record(json!({"event": "presence_unknown", "subject": key,
                    "generation": generation, "error": error}));
                false
            }
            Presence::Starting(phase) => {
                let state = format!("sandbox stayed {phase}");
                self.not_serving(key, &record, generation, &state, false, Loss::Counted)
                    .await;
                false
            }
            Presence::Failed(failure) => {
                let state = format!("sandbox stayed {failure}");
                let loss = match failure {
                    // No room and a slow start say nothing about the sandbox, which waits
                    // for as long as they last (`workspace/start_wait.rs`).
                    Failure::StartTimedOut => Loss::Uncounted,
                    Failure::Gone | Failure::Other => Loss::Counted,
                };
                self.not_serving(key, &record, generation, &state, false, loss)
                    .await;
                false
            }
            Presence::Quota | Presence::Unschedulable | Presence::DiskLost => {
                let state = "sandbox stayed unschedulable";
                self.not_serving(key, &record, generation, state, true, Loss::Uncounted)
                    .await;
                false
            }
            // Nothing of it asks for a node until recovery starts it again.
            Presence::Asleep => {
                let reason = "sandbox found no machine and waits to be started again";
                self.lose(key, &record, generation, reason, Loss::Uncounted)
                    .await;
                false
            }
            // System wants it serving, so this stop was not planned.
            Presence::Stopped => {
                let reason = "sandbox stopped outside System";
                self.lose(key, &record, generation, reason, Loss::Uncounted)
                    .await;
                false
            }
            Presence::Ready => {
                // A workspace behind the installed image keeps serving until it is
                // quiet and no other is being replaced (`workspace/image.rs`).
                if self
                    .replace_workspace_image(key, generation, quiet_seconds)
                    .await
                {
                    return false;
                }
                // Open tunnels are kept: a check must not interrupt live traffic.
                if !self.tunnels.contains_key(key)
                    && let Err(error) = self.forward(key).await
                {
                    self.store
                        .record(json!({"event": "forward_pending", "subject": key,
                        "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                    return false;
                }
                if !self.relays.contains_key(key)
                    && let Some(binding) = &record.binding_id
                {
                    let _ = self.start_relay(key, binding, generation);
                    let _ = self.publish_route(key);
                }
                // A changed execution grant needs a new workspace generation, unless
                // only its revision and the host Agent's address changed and System
                // signs for the booted revision.
                if record.kind.as_deref() == Some("workspace")
                    && self.booted_under_other_grant(&record, signed_revision)
                {
                    let reason = "organization execution grant changed";
                    self.lose(key, &record, generation, reason, Loss::Planned)
                        .await;
                    return false;
                }
                // One probe: each opens a placement connection, which access rate-limits.
                if boot::healthy(&self.http, record.port, Duration::ZERO)
                    .await
                    .is_ok()
                {
                    self.starting_since.remove(key);
                    self.counted_losses.remove(key);
                    self.backoff
                        .recovered(key.strip_prefix("workspace:").unwrap_or(key));
                    return true;
                }
                // A probe the gateway or Access declined learned nothing: keep the window.
                if self.refused.get(key).is_some_and(tunnel::Refused::get) {
                    self.store
                        .record(json!({"event": "probe_refused", "subject": key,
                        "generation": generation}));
                    return false;
                }
                // Every process in it restarted outside System (a gateway restart does
                // this on Docker and Podman): its bootstrap waits for an agent and will
                // not answer however long the window runs. Replace it now, as a stop
                // outside System is.
                if self.restarted_outside_system(&record).await {
                    let reason = "sandbox restarted outside System";
                    self.lose(key, &record, generation, reason, Loss::Uncounted)
                        .await;
                    return false;
                }
                let state = "agent did not answer";
                self.not_serving(key, &record, generation, state, false, Loss::Counted)
                    .await;
                false
            }
        }
    }

    /// Whether a sandbox this owner delivered an agent to waits for one again
    /// (`agent_bundle::awaits_delivery`). A sandbox whose image carries its own agent
    /// has no recorded digest and is never asked.
    async fn restarted_outside_system(&self, record: &Record) -> bool {
        let (Some(_), Some(authority), Some(id)) = (
            record.agent_digest.as_ref(),
            record.authority.as_ref(),
            record.sandbox_id.as_deref(),
        ) else {
            return false;
        };
        agent_bundle::awaits_delivery(self.placement.as_ref(), authority, &record.name, id).await
    }

    /// A sandbox that exists but does not serve gets CAPACITY_WINDOW while it waits
    /// for a node, then STARTUP_WINDOW to recover, then is reported lost. Recovery
    /// decides whether the same sandbox can serve.
    async fn not_serving(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
        state: &str,
        unschedulable: bool,
        loss: Loss,
    ) {
        let (opened, expired, name) = self.not_serving_window(key, unschedulable);
        // Journal the window once; rechecks every five seconds add nothing.
        if opened {
            self.store
                .record(json!({"event": "not_serving", "subject": key,
                "generation": generation, "state": state}));
        }
        if expired {
            let reason = format!("{state} beyond the {name} window");
            self.lose(key, record, generation, &reason, loss).await;
        }
    }

    /// Counts one more refused start of the environment's existing sandbox; true once the
    /// refusals span `window` and number at least three.
    fn start_keeps_failing(&mut self, key: &str, now: Instant, window: Duration) -> bool {
        lasts(&mut self.start_failing, key, now, window)
    }

    /// Counts one more look that found the volume behind the environment's disk gone; true
    /// once at least three such looks in a row span STARTUP_WINDOW.
    fn disk_stays_lost(&mut self, key: &str, now: Instant) -> bool {
        lasts(&mut self.disk_lost, key, now, STARTUP_WINDOW)
    }

    /// Ends the count of `disk_stays_lost` when a look finds the disk again.
    fn note_presence_disk(&mut self, key: &str, presence: &Presence) {
        if !matches!(presence, Presence::DiskLost | Presence::Unknown(_)) {
            self.disk_lost.remove(key);
        }
    }

    /// The environment's sandbox started, or another takes its place.
    fn forget_refusals(&mut self, key: &str) {
        self.start_failing.remove(key);
        self.disk_lost.remove(key);
    }

    /// The not-serving window of `key`'s sandbox, opened now when none is open:
    /// CAPACITY_WINDOW while it waits for a node, STARTUP_WINDOW once a node took it.
    /// Returns whether it opened now, whether it expired, and its name. An expired
    /// window closes, so the next one starts afresh.
    fn not_serving_window(&mut self, key: &str, unschedulable: bool) -> (bool, bool, &'static str) {
        let (since, window, name) = if unschedulable {
            (&mut self.unschedulable_since, CAPACITY_WINDOW, "capacity")
        } else {
            (&mut self.starting_since, STARTUP_WINDOW, "startup")
        };
        let opened = !since.contains_key(key);
        let expired = since
            .entry(key.to_owned())
            .or_insert_with(Instant::now)
            .elapsed()
            >= window;
        if expired {
            since.remove(key);
        }
        (opened, expired, name)
    }

    /// Closes both not-serving windows of `key`: its sandbox is new, or serves.
    fn close_windows(&mut self, key: &str) {
        self.starting_since.remove(key);
        self.unschedulable_since.remove(key);
    }

    /// A command the owner runs in a sandbox failed. It gets STARTUP_WINDOW to recover,
    /// then counts as a loss, so recovery escalates to a reboot and then a replacement
    /// instead of retrying forever. A refusal by the gateway or Access itself is no
    /// evidence about the sandbox: it neither starts nor ends the window, and the
    /// caller backs off. True when the loss was reported.
    async fn exec_failed(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
        error: &anyhow::Error,
    ) -> bool {
        if backoff::refused_by_caller(error) {
            return false;
        }
        let error = format!("{error:#}").chars().take(200).collect::<String>();
        let since = match self.exec_failing_since.get(key) {
            Some(since) => *since,
            None => {
                self.store
                    .record(json!({"event": "exec_failing", "subject": key,
                    "generation": generation, "error": error}));
                *self
                    .exec_failing_since
                    .entry(key.to_owned())
                    .or_insert_with(Instant::now)
            }
        };
        if since.elapsed() < STARTUP_WINDOW {
            return false;
        }
        let reason = format!("sandbox commands failed beyond the startup window: {error}");
        self.lose(key, record, generation, &reason, Loss::Counted)
            .await;
        true
    }

    /// Reports that an environment System wants serving cannot serve, counting the
    /// loss against its sandbox when `loss` says so (see `Owner::counted_losses`). System
    /// fences the generation, revokes its key and asks for the next one, which
    /// recovery brings up. A refusal means System no longer wants it serving.
    /// Returns true when System accepted the loss.
    async fn lose(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
        reason: &str,
        loss: Loss,
    ) -> bool {
        if loss == Loss::Counted
            && let Some(sandbox) = &record.sandbox_id
        {
            let losses = self
                .counted_losses
                .get(key)
                .filter(|(counted, _)| counted == sandbox)
                .map_or(0, |(_, losses)| *losses);
            self.counted_losses
                .insert(key.to_owned(), (sandbox.clone(), losses + 1));
        }
        // A lost sandbox no longer serves, so a pending provider revision waits for
        // the next check instead of refreshing it at once.
        self.served.remove(key);
        self.unforward(key).await;
        self.exec_failing_since.remove(key);
        // Each counted loss delays the next boot, and too many with no healthy
        // answer between them stop it: a boot that is reported lost minutes later
        // otherwise restarts at once, for as long as the cause lasts.
        let subject = key.strip_prefix("workspace:").unwrap_or(key);
        let mut reason = reason.to_owned();
        let mut parked = false;
        if loss == Loss::Counted {
            let (streak, delay) = self.backoff.lost(subject, Instant::now());
            if streak >= backoff::MAX_LOSSES {
                self.backoff.park_after_loss(
                    subject,
                    &park_state(&json!("run"), &json!("lost"), &json!(generation)),
                );
                parked = true;
                // Studio parses this fixed prefix; `loss_reason` cuts only the cause.
                reason =
                    format!("restarts stopped after {streak} failed tries; last cause: {reason}");
            }
            self.store
                .record(json!({"event": "loss_backoff", "subject": key,
                "generation": generation, "losses": streak, "parked": parked,
                "retryAfterMs": delay.as_millis() as u64}));
        }
        let reason = &loss_reason(&reason);
        let (event, body) = match key.strip_prefix("workspace:") {
            Some(project) => (
                "workspace_lost",
                json!({"action": "workspace_lost", "projectId": project,
                    "generation": generation, "reason": reason}),
            ),
            None => (
                "thread_lost",
                json!({"action": "lost", "threadId": key, "generation": generation,
                    "reason": reason}),
            ),
        };
        let report = self.api(body).await;
        let accepted = report.is_ok();
        let outcome = match report {
            Ok(_) if parked && key.starts_with("workspace:") => {
                // One clear answer for the person's next start request.
                self.queue_workspace_start_failure(
                    subject,
                    &json!("lost"),
                    &json!(generation),
                    "startup_failed",
                    None,
                );
                event
            }
            Ok(_) if loss == Loss::Planned => "workspace_restarting",
            Ok(_) => event,
            Err(error) if format!("{error:#}").contains("409") => "loss_refused",
            Err(_) => "loss_report_pending",
        };
        let mut ended = json!({"event": outcome, "subject": key,
            "sandboxId": record.sandbox_id, "generation": generation, "reason": reason,
            "counted": loss == Loss::Counted});
        if outcome == "workspace_restarting" {
            ended["level"] = json!("info");
            ended["filesKept"] = json!(true);
        }
        self.store.record(ended);
        accepted
    }

    /// A starting generation with no boot in progress whose agent already serves it:
    /// its boot finished, but the owner restarted before it reported ready, as an
    /// owner that runs out of memory does (hosted, 1 Dec 2026: each restart rebooted
    /// every workspace). The sandbox serves this generation's recorded binding, so the
    /// owner waits for its agent and publishes it ready instead of rebooting it. Any
    /// doubt (no recorded boot, another binding, an unreadable answer) leaves it to
    /// `report_unbooted`. True when the wait started.
    async fn adopt_served_boot(&mut self, key: &str, generation: i64) -> bool {
        let Some(record) = self.store.records.get(key).cloned() else {
            return false;
        };
        let (Some(sandbox), Some(binding), Some(authority)) = (
            record.sandbox_id.clone(),
            record.binding_id.clone(),
            record.authority.clone(),
        ) else {
            return false;
        };
        if record.generation != Some(generation) || self.adopted_boots.get(key) == Some(&generation)
        {
            return false;
        }
        let served = self
            .placement
            .capture(
                &authority,
                &record.name,
                &sandbox,
                vec!["/bin/cat".into(), SERVED_BINDING.into()],
            )
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<crate::minion::Binding>(&bytes).ok());
        let serves = served.is_some_and(|served| {
            served.binding_id.to_string() == binding
                && u64::try_from(generation).ok() == Some(served.generation)
                && served.sandbox_id == sandbox
                && served.sandbox_name == record.name
        });
        // A restarted owner has no tunnels yet: open them before waiting on the agent.
        if !serves || (!self.tunnels.contains_key(key) && self.forward(key).await.is_err()) {
            return false;
        }
        let ready = match key.strip_prefix("workspace:") {
            Some(project) => Ready::Workspace {
                project: project.to_owned(),
                sandbox,
                generation,
                binding,
                started: Instant::now(),
            },
            None => Ready::Thread {
                thread: key.to_owned(),
                sandbox,
                generation,
                binding,
                started: Instant::now(),
            },
        };
        self.adopted_boots.insert(key.to_owned(), generation);
        self.store
            .record(json!({"event": "boot_adopted", "subject": key, "generation": generation}));
        self.await_ready_after(key, record.port, ready, Duration::ZERO, None);
        true
    }

    /// A starting generation with no boot in progress is never reported ready: its
    /// boot failed after activation, or the owner process running it stopped. An
    /// agent may still answer, so it is reported lost instead, and recovery boots the
    /// next generation (rebooting a running sandbox first). A boot the gateway or
    /// Access declined is not such a generation: `resume_refused_boot` places it again.
    async fn report_unbooted(&mut self, key: &str, generation: i64) -> Result<()> {
        let record = self.store.records.get(key).cloned().unwrap_or_default();
        // A transient `ready` report failure or an owner restart mid-boot also lands
        // here, costing one reboot and a new generation: losing it is the safe
        // direction, since an answering agent may be the previous generation's.
        self.lose(key, &record, generation, UNBOOTED, Loss::Uncounted)
            .await;
        // A failure keeps the subject's backoff growing, so a boot that keeps failing
        // does not spend a generation and a gateway admission on every pass.
        bail!("generation {generation} was {UNBOOTED}")
    }

    /// Opens owner-local tunnels to the agent and relay ports of one environment.
    async fn forward(&mut self, key: &str) -> Result<()> {
        if let Some(tunnels) = self.tunnels.remove(key) {
            tunnel::close(tunnels).await;
        }
        let record = self.store.get(key)?.clone();
        let authority = self.authority(key)?;
        let id = record.sandbox_id.clone().context("no recorded sandbox")?;
        let relay_port = match record.relay_port {
            Some(port) => port,
            None => self.free_port(self.config.relay_first_port)?,
        };
        let refused = tunnel::Refused::default();
        let agent = tunnel::open(
            self.placement.clone(),
            authority.clone(),
            record.name.clone(),
            id.clone(),
            system_identity::AGENT_PORT,
            record.port,
            refused.clone(),
        )
        .await?;
        let relay = match tunnel::open(
            self.placement.clone(),
            authority,
            record.name.clone(),
            id,
            system_identity::SYSTEM_RELAY_PORT,
            relay_port,
            tunnel::Refused::default(),
        )
        .await
        {
            Ok(relay) => relay,
            Err(error) => {
                tunnel::close([agent]).await;
                return Err(error);
            }
        };
        self.tunnels.insert(key.to_owned(), [agent, relay]);
        self.refused.insert(key.to_owned(), refused);
        self.store.update(key, |r| Record {
            relay_port: Some(relay_port),
            ..r
        })
    }

    /// Lets Studio reach this generation through the private ingress.
    fn publish_route(&mut self, key: &str) -> Result<()> {
        let record = self.store.get(key)?.clone();
        self.routes.set(
            &record.name,
            route::Route {
                port: record.port,
                verify_key: record.verify_key.clone().context("no verify key")?,
                principal: record
                    .system_principal
                    .clone()
                    .context("no System principal")?,
            },
        );
        Ok(())
    }

    fn start_relay(&mut self, key: &str, binding: &str, generation: i64) -> Result<()> {
        if let Some(task) = self.relays.remove(key) {
            task.abort();
        }
        let mut record = self.store.get(key)?.clone();
        record.binding_id = Some(binding.to_owned());
        record.generation = Some(generation);
        let activity = agent_activity::Activity::new();
        let task = relay::start(
            &record,
            self.config.system_url.clone(),
            self.config.identity.clone(),
            self.ingress.clone(),
            self.placement.clone(),
            self.drain.clone(),
            activity.clone(),
        )?;
        self.relays.insert(key.to_owned(), task);
        self.activity.insert(key.to_owned(), activity);
        Ok(())
    }

    async fn unforward(&mut self, key: &str) {
        if let Some(booting) = self.booting.remove(key) {
            booting.cancel();
        }
        self.refused_boots.remove(key);
        if let Some(task) = self.relays.remove(key) {
            task.abort();
        }
        self.activity.remove(key);
        self.refused.remove(key);
        if let Some(record) = self.store.records.get(key) {
            self.routes.remove(&record.name);
        }
        if let Some(tunnels) = self.tunnels.remove(key) {
            tunnel::close(tunnels).await;
        }
    }
}

/// Studio records at most this many bytes of a loss reason, and refuses a longer one
/// (`team_work.rs` `text(input, "reason", 200)`). A refused report leaves the loss
/// unrecorded, and the next report fails the same way.
const LOSS_REASON_BYTES: usize = 200;

/// A loss reason Studio accepts: the cause it names first, its tail cut at a character
/// boundary and ended with "…" to fit LOSS_REASON_BYTES. NUL, which Studio refuses, is
/// replaced.
fn loss_reason(reason: &str) -> String {
    let reason = reason.replace('\0', " ");
    if reason.len() <= LOSS_REASON_BYTES {
        return reason;
    }
    const MORE: &str = "…";
    let mut end = LOSS_REASON_BYTES - MORE.len();
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{MORE}", &reason[..end])
}

#[cfg(test)]
mod recheck_tests {
    use super::{CHECK_INTERVAL, RECHECK_INTERVAL, recheck_pause};

    #[test]
    fn a_generation_that_stays_down_is_checked_less_often_up_to_the_serving_check() {
        assert_eq!(recheck_pause(1), RECHECK_INTERVAL);
        assert_eq!(recheck_pause(2), RECHECK_INTERVAL);
        assert_eq!(recheck_pause(3), RECHECK_INTERVAL * 2);
        assert_eq!(recheck_pause(4), RECHECK_INTERVAL * 4);
        for idle_checks in [5, 6, 60, u32::MAX] {
            assert_eq!(recheck_pause(idle_checks), CHECK_INTERVAL);
        }
        // Three minutes down: 36 lookups before.
        let mut elapsed = std::time::Duration::ZERO;
        let mut checks = 0;
        while elapsed < std::time::Duration::from_secs(180) {
            checks += 1;
            elapsed += recheck_pause(checks);
        }
        assert_eq!(checks, 9);
    }
}
