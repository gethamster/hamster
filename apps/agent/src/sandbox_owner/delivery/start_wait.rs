//! A thread's sandbox that waits to start keeps its disk, and so its files, as a team
//! workspace does (`workspace/start_wait.rs`). No free machine, a limit of the gateway and
//! a slow start say nothing about the sandbox, so it is tried again for as long as its
//! thread wants to run. Until 24 December 2026 the owner deleted it after ten minutes: the
//! gateway refuses to stop a sandbox that is starting, so the restart that was to save it
//! could not succeed. A start the provider put to sleep is repeated on the same sandbox
//! (`start_asleep`). Only a disk the cluster lost, a sandbox it no longer has, or one that
//! fails for another cause is replaced.
use crate::sandbox_owner::backoff::StartWait;
use crate::sandbox_owner::*;

/// Whether an agent began to boot in this sandbox, so that its disk can hold a person's
/// files. The generation is recorded before the first boot file is uploaded.
fn holds_files(record: &Record) -> bool {
    record.generation.is_some() || record.agent_digest.is_some()
}

/// Whether the provider is still carrying out a start or a stop of the sandbox. The other
/// phases `Presence::Starting` covers, such as an ended main process, last until a restart.
fn on_its_way(phase: &str) -> bool {
    matches!(phase, "Provisioning" | "Starting" | "Stopping")
}

/// How often Studio hears that a thread's sandbox still waits for a machine. Studio stops
/// saying so when it hears nothing for 150 seconds (`team_work::machine_wait`).
const REPORT_EVERY: Duration = Duration::from_secs(60);

/// What waits for the machine, so that Studio promises no files that are not there: the
/// target of a move, the sandbox with the thread's files, or one that holds none yet.
fn what_waits(record: Option<&Record>) -> &'static str {
    match record {
        Some(record) if record.promotion.is_some() => "move",
        Some(record) if holds_files(record) => "kept",
        _ => "new",
    }
}

impl Owner {
    /// The wait to report for a thread's sandbox that only waits to start; `None` when
    /// what the provider says of it is not a wait. A lost disk is one until it was seen
    /// for STARTUP_WINDOW. A sandbox that never booted holds nobody's files, so one that
    /// stays starting on its machine may be replaced.
    pub(in crate::sandbox_owner) fn thread_start_wait(
        &mut self,
        thread: &str,
        record: &Record,
        presence: &Presence,
    ) -> Option<anyhow::Error> {
        let now = Instant::now();
        match presence {
            Presence::Quota => Some(capacity::disk_wait()),
            Presence::Unschedulable => {
                self.unschedulable_since
                    .entry(thread.to_owned())
                    .or_insert(now);
                Some(backoff::no_capacity("OpenShell placement returned"))
            }
            Presence::Asleep => Some(self.start_waits.asleep(thread)),
            Presence::Failed(Failure::StartTimedOut) if self.start_waits.for_room(thread) => {
                Some(backoff::still_no_capacity())
            }
            Presence::Failed(Failure::StartTimedOut) => Some(StartWait::Slow.into()),
            Presence::Starting(phase) if on_its_way(phase) && holds_files(record) => {
                Some(StartWait::Slow.into())
            }
            Presence::DiskLost if !self.disk_stays_lost(thread, now) => {
                Some(StartWait::DiskLost.into())
            }
            _ => None,
        }
    }

    /// Starts a thread's sandbox whose start the provider put to sleep once more. After
    /// five minutes without a machine OpenShell's Kubernetes driver removes the pod, so
    /// nothing asks the cluster for a machine any more, while the gateway says `Starting`
    /// until its own deadline 30 minutes after the start. Until then the gateway refuses a
    /// stop and repeats a start of the same sandbox. The owner asked for the stop first, so
    /// on 24 December 2026 threads went on waiting after there was room again. Nothing is
    /// stopped or deleted here. Only a start that sleeps is repeated: for one under way the
    /// driver removes the pod and begins again, which gives up a machine that is loading
    /// the image.
    pub(in crate::sandbox_owner) async fn start_asleep(
        &mut self,
        thread: &str,
        record: &Record,
        sandbox: &str,
    ) -> Result<()> {
        self.unforward(thread).await;
        let authority = self.authority(thread)?;
        let started = self.placement.start(&authority, &record.name, sandbox);
        let Err(error) = started.await else {
            self.forget_refusals(thread);
            self.close_windows(thread);
            return Ok(());
        };
        let presence = if backoff::awaiting_capacity(&error) {
            Presence::Unschedulable
        } else if backoff::refused_by_caller(&error) || backoff::permanent(&error) {
            return Err(error);
        } else {
            self.store
                .record(json!({"event": "restart_failed", "threadId": thread,
                "error": format!("{error:#}").chars().take(200).collect::<String>()}));
            self.presence(record).await
        };
        Err(self
            .thread_start_wait(thread, record, &presence)
            .unwrap_or(error))
    }

    /// Ends the wait of a thread that serves or is not wanted, and alerts once about one
    /// that has lasted CAPACITY_WINDOW. Nothing else tells an operator about it, because
    /// the wait itself never ends in a failure.
    pub(in crate::sandbox_owner) fn watch_thread_wait(&mut self, thread: &str, work: &Value) {
        if work["want"] != "run" || work["phase"] == "active" {
            self.start_waits.over(thread);
            return;
        }
        let Some((cause, waited)) =
            self.start_waits
                .alert_due(thread, Instant::now(), CAPACITY_WINDOW)
        else {
            return;
        };
        let minutes = waited.as_secs() / 60;
        // A move waits for its target; the thread's files stay in the sandbox it leaves.
        let name = self.store.records.get(thread).map_or("not created", |r| {
            r.promotion
                .as_ref()
                .map_or(r.name.as_str(), |intent| intent.target_name.as_str())
        });
        let waits = match cause {
            StartWait::Room => "for a free machine",
            StartWait::Slow | StartWait::DiskLost => "to start",
        };
        let message = format!(
            "thread {thread}: its sandbox ({name}) has waited {minutes} minutes {waits}. Its files are kept and it is tried again."
        );
        tracing::error!(subject = thread, minutes, "{message}");
        self.store.record(
            json!({"event": "thread_start_wait_alert", "subject": thread,
            "phase": work["phase"], "generation": work["generation"],
            "cause": format!("{cause:?}"), "waitedSeconds": waited.as_secs()}),
        );
        self.alerts.send("thread_waits_to_start", thread, &message);
    }

    /// Tells Studio that a thread that is to start waits for a free machine, so that people
    /// read why nothing happens, and when it no longer does. A boot ends the wait in Studio
    /// too. An older Studio refuses the report (400) and keeps the text of an ordinary start.
    pub(in crate::sandbox_owner) async fn report_machine_wait(
        &mut self,
        thread: &str,
        work: &Value,
    ) {
        let phase = work["phase"].as_str();
        if work["want"] != "run" || !matches!(phase, Some("requested" | "suspended" | "lost")) {
            return;
        }
        let now = Instant::now();
        let Some(waits) = self.start_waits.machine_report(thread, now, REPORT_EVERY) else {
            return;
        };
        let waits = waits.then(|| what_waits(self.store.records.get(thread)));
        let body = json!({"action": "machine_wait", "threadId": thread,
            "phase": phase, "generation": work["generation"], "waits": waits});
        if let Err(error) = self.api(body).await {
            tracing::debug!(
                subject = thread,
                "Studio did not record a wait for a machine: {error:#}"
            );
        }
    }
}
