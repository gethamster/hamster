//! The owner's project snapshot builder.
//!
//! The owner claims one queued build (or, when none is queued, one trial) at a
//! time from Studio and runs it in a short-lived `sb-<project>` sandbox placed
//! from the pinned `snapshot-builder` template on a runtime that can run Docker
//! builds. The sandbox holds no source credential: Studio serves each
//! repository the project links as a git bundle, which the owner copies in
//! (see `snapshot_bundles`). The sandbox builds the repositories' recipes as
//! chained stages on the runtime's current thread-minion image and runs the
//! offline checks (see `snapshot_stages`).
//!
//! A build saves the snapshot and its base to an image archive. The owner
//! downloads it and hands it to sandbox access, which verifies it, chooses the
//! repository and pushes it with its own credential; the owner then records the
//! pushed image in Studio. No registry credential is ever in the sandbox or the
//! owner. A build whose stages are unchanged on the same base (the fingerprint)
//! records the current snapshot again, without an image build.
//!
//! The build daemon never pulls: the owner loads the runtime's thread image
//! into it from sandbox access when it lacks it (see `snapshot_base`). A recipe
//! that names the `gitdeps` build context gets the GitHub git dependencies its
//! lockfiles pin, which Studio fetches with the project's GitHub access and
//! the sandbox mirrors from bundles (see `snapshot_stages::MIRROR`), so no
//! credential enters the sandbox or the build.
//!
//! A trial builds one repository at an exact commit (optionally with an
//! uploaded recipe) with the others at their default-branch heads, runs the
//! checks and records only passed or failed: it is never uploaded or served.
use super::placement::{Authority, Create, Placement, SYSTEM_PLACEMENT_ACTOR};
use super::snapshot_base;
use super::snapshot_protect;
use super::snapshot_stages::{
    self as stages, ENVIRONMENTS, EXIT_BUILD, EXIT_CHECK, EXIT_USER, FINISH, GIT_DEPENDENCIES,
    GITDEPS_CONTEXT, MAX_REPOSITORIES, OBJECTS, RECIPE, STAGES, TARGET_CHECK,
};
use crate::openshell::runtime::Runtime;
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use system_sandbox_placement_policy::SandboxPolicy;
use uuid::Uuid;

/// The placement template of a build sandbox (sandbox access pins its policy).
pub const BUILDER_TEMPLATE: &str = "snapshot-builder";
/// How often the owner asks Studio for a queued build.
const POLL: Duration = Duration::from_secs(20);
/// The longest a whole build (clones, stages, offline checks) may take. Studio's
/// lease (60 minutes) is longer, so a live build is never claimed twice.
const BUILD_TIMEOUT: Duration = Duration::from_secs(45 * 60);
/// The largest image archive the owner downloads; access refuses more.
const MAX_ARCHIVE: u64 = 24 * 1024 * 1024 * 1024;
/// Tries to download the image archive before the build fails.
const DOWNLOAD_ATTEMPTS: u32 = 3;
/// How often a detached build step is polled, and how many polls in a row may
/// fail (about a minute) before the step counts as lost.
const DETACHED_POLL: Duration = Duration::from_secs(5);
const DETACHED_POLL_FAILURES: u32 = 12;
/// The pause between download tries.
const DOWNLOAD_BACKOFF: Duration = Duration::from_secs(5);
/// How often a failed build sandbox placement is retried.
const PLACEMENT_RETRIES: u32 = 8;
/// The build log tail recorded with a failed build.
const LOG_TAIL: u64 = 16 * 1024;
/// The longest the thread image download waits for a response or the next chunk.
const IDLE: Duration = Duration::from_secs(120);
/// How long the owner waits before asking a busy sandbox access again.
const BUSY_RETRY: Duration = Duration::from_secs(15);

/// What the owner needs to build its tenant's snapshots.
pub struct Builder {
    pub placement: Arc<dyn Placement>,
    pub identity: system_identity::ServiceClient,
    pub system_url: String,
    pub sandbox_access: String,
    pub sandbox_access_ca: Option<PathBuf>,
    pub policy: SandboxPolicy,
    pub docker_host: Option<String>,
    /// The thread policy of each runtime, for the check on the target runtime.
    pub thread_policy: SandboxPolicy,
    pub standard_thread_policy: Option<SandboxPolicy>,
    pub scratch: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Targets {
    runtimes: Vec<Target>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    runtime: Runtime,
    thread_image: String,
    #[serde(default)]
    snapshot_prefix: Option<String>,
    #[serde(default)]
    builder: bool,
}

/// One repository of the claimed project, in link order. Studio serves its
/// source (see `snapshot_bundles`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    provider: String,
    repository_id: String,
    full_name: String,
}

/// What a claimed job asks for.
#[derive(Debug)]
enum Work {
    Build {
        trigger: Option<String>,
        /// The claim's `startedAt`, sent back so only this claim records.
        claimed_at: Option<String>,
        current: Option<Value>,
    },
    Trial {
        id: Uuid,
        /// The claim's `startedAt`, sent back so only this claim records.
        claimed_at: Option<String>,
        repository: String,
        commit: String,
        recipe: Option<Vec<u8>>,
    },
}

/// The recipe check's findings when it refuses `recipe`. The build sandbox holds
/// the checkout, so only the recipe itself is checked here.
fn refused_recipe(recipe: &[u8]) -> Option<String> {
    let report = system_sandbox_recipe::check(recipe, None);
    (!report.ok).then(|| system_sandbox_recipe::human(&report))
}

/// One claimed build or trial.
#[derive(Debug)]
struct Job {
    project: Uuid,
    organization: String,
    runtime: Runtime,
    repositories: Vec<Repository>,
    work: Work,
}

/// How a job ended.
enum Outcome {
    /// No repository has a recipe (or the project has none).
    None(String),
    Failed(String),
    /// A trial's checks passed.
    Passed(String),
    /// A build is ready: pushed (or unchanged) as `image`.
    Ready {
        image: String,
        log: String,
    },
}

/// What the build sandbox read from the sources, recorded with the outcome.
#[derive(Default)]
struct Sources {
    records: Vec<Value>,
    fingerprint: Option<String>,
    commit: Option<String>,
    /// The trial repository's recipe digest.
    trial_recipe: Option<String>,
}

fn journal(event: Value) {
    println!("{}", json!({"snapshot": event}));
}

fn runtime_name(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::Standard => "standard",
        Runtime::Docker => "docker",
    }
}

/// `sb-<first 12 hex of the project>-<3 random alphanumerics>`, within the
/// provider's 19 characters. Access pins a name to its first creation, so each
/// build sandbox gets a new name.
fn sandbox_name(project: Uuid) -> String {
    let random = Uuid::new_v4().simple().to_string();
    format!(
        "sb-{}-{}",
        &project.simple().to_string()[..12],
        &random[..3]
    )
}

/// The build sandbox an earlier (interrupted) owner left for a project.
#[derive(serde::Serialize, Deserialize)]
struct Placed {
    name: String,
    id: String,
    /// The Studio record that fails this sandbox's claim. An owner that stops
    /// mid-build never records its claim, which then shows "building" until the
    /// lease ends; the next owner sends this at start (see `sweep_scratch`).
    /// Studio refuses it unless that claim is still the latest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interrupted: Option<Interrupted>,
}

#[derive(serde::Serialize, Deserialize)]
struct Interrupted {
    path: String,
    body: Value,
}

/// Starts with "The snapshot build could not run", which Studio's page reads as
/// a builder problem rather than a recipe problem.
const INTERRUPTED: &str = "The snapshot build could not run: the builder restarted while it was building. Rebuild to try again.";

/// The record that fails `job`'s claim as interrupted.
fn interrupted(job: &Job) -> Interrupted {
    match &job.work {
        Work::Trial { id, claimed_at, .. } => Interrupted {
            path: format!("/internal/project-snapshot-trials/{id}/record"),
            body: json!({"status": "failed", "logTail": INTERRUPTED, "claimedAt": claimed_at}),
        },
        Work::Build {
            trigger,
            claimed_at,
            ..
        } => Interrupted {
            path: "/internal/project-snapshots/record".into(),
            body: json!({"status": "failed", "fingerprint": "unknown", "sourceCommit": "0".repeat(40),
                "logTail": INTERRUPTED, "projectId": job.project, "runtime": runtime_name(job.runtime),
                "trigger": trigger, "claimedAt": claimed_at}),
        },
    }
}

/// A verify sandbox (`sv-`) placed on the target runtime and not yet deleted.
/// It carries its authority because the runtime differs from the build's.
#[derive(serde::Serialize, Deserialize)]
struct PlacedVerify {
    name: String,
    id: String,
    authority: Authority,
}

/// Where the owner records the verify sandbox of a project.
fn verify_record(scratch: &std::path::Path, project: Uuid) -> PathBuf {
    scratch.join(format!("{}.verify.json", project.simple()))
}

/// Deletes the verify sandbox the record at `path` names, then the record.
/// `false` when there is no (readable) record. A failed delete keeps the
/// record so the next sweep retries.
async fn sweep_verify(placement: &dyn Placement, path: &std::path::Path) -> Result<bool> {
    let Ok(bytes) = tokio::fs::read(path).await else {
        return Ok(false);
    };
    let Ok(stale) = serde_json::from_slice::<PlacedVerify>(&bytes) else {
        let _ = tokio::fs::remove_file(path).await;
        return Ok(false);
    };
    placement
        .delete(&stale.authority, &stale.name, &stale.id)
        .await
        .with_context(|| format!("deleting the stale verify sandbox {}", stale.name))?;
    let _ = tokio::fs::remove_file(path).await;
    journal(json!({"event": "stale_verify_deleted", "sandbox": stale.name}));
    Ok(true)
}

/// Access's refusal body, `{"error":{"code","message"}}`, as one line.
fn refusal(status: reqwest::StatusCode, body: &Value) -> String {
    let error = &body["error"];
    let code = error["code"]
        .as_str()
        .or(error.as_str())
        .unwrap_or("refused");
    match error["message"].as_str().filter(|message| *message != code) {
        Some(message) => format!("{status} {code}: {message}"),
        None => format!("{status} {code}"),
    }
}

impl Builder {
    fn access_http(&self) -> Result<reqwest::Client> {
        let mut client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10));
        if let Some(ca) = &self.sandbox_access_ca {
            client =
                client.add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(ca)?)?);
        }
        Ok(client.build()?)
    }

    async fn targets(&self) -> Result<Targets> {
        Ok(self
            .access_http()?
            .get(format!(
                "{}/v1/owner/snapshot-targets",
                self.sandbox_access.trim_end_matches('/')
            ))
            .timeout(Duration::from_secs(30))
            .bearer_auth(self.identity.bearer().await?)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// Downloads the runtime's thread image archive from sandbox access to
    /// `path` (at most [`snapshot_base::MAX_ARCHIVE`] bytes). Access serves a
    /// few at a time; a busy answer is retried (the caller bounds the time).
    /// A response or chunk that does not arrive within [`IDLE`] fails it.
    async fn thread_image(&self, runtime: Runtime, path: &std::path::Path) -> Result<()> {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;
        let response = loop {
            let request = self
                .access_http()?
                .get(format!(
                    "{}/v1/owner/thread-image",
                    self.sandbox_access.trim_end_matches('/')
                ))
                .query(&[("runtime", runtime_name(runtime))])
                .bearer_auth(self.identity.bearer().await?)
                .send();
            let response = tokio::time::timeout(IDLE, request)
                .await
                .context("sandbox access did not answer")??;
            if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
                break response;
            }
            tokio::time::sleep(BUSY_RETRY).await;
        };
        let status = response.status();
        if !status.is_success() {
            let body: Value = response.json().await.unwrap_or(Value::Null);
            bail!("{}", refusal(status, &body));
        }
        ensure!(
            response
                .content_length()
                .is_none_or(|length| length <= snapshot_base::MAX_ARCHIVE),
            "the thread image archive is too large"
        );
        let mut file = tokio::fs::File::create(path).await?;
        let mut size = 0u64;
        let mut body = response.bytes_stream();
        while let Some(chunk) = tokio::time::timeout(IDLE, body.next())
            .await
            .context("the thread image download stalled")?
        {
            let chunk = chunk?;
            size += chunk.len() as u64;
            ensure!(
                size <= snapshot_base::MAX_ARCHIVE,
                "the thread image archive is too large"
            );
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        Ok(())
    }

    async fn studio(&self, path: &str, body: Value) -> Result<Value> {
        let (status, text) = self.post(path, body).await?;
        ensure!(
            status.is_success(),
            "Studio {path} returned {status}: {}",
            text.chars().take(300).collect::<String>()
        );
        Ok(serde_json::from_str(&text)?)
    }

    /// Records one build result. `false` when Studio refuses it with 409: a
    /// newer claim (a lease takeover) or another build on that runtime
    /// superseded it, so the result is dropped instead of retried.
    async fn record_snapshot(&self, record: Value) -> Result<bool> {
        let path = "/internal/project-snapshots/record";
        let (status, text) = self.post(path, record).await?;
        recorded(status, &text)
    }

    async fn post(&self, path: &str, body: Value) -> Result<(reqwest::StatusCode, String)> {
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()?
            .post(format!("{}{path}", self.system_url.trim_end_matches('/')))
            .bearer_auth(self.identity.bearer().await?)
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        Ok((status, response.text().await.unwrap_or_default()))
    }

    /// Deletes the verify sandboxes an earlier owner left (every record) and
    /// the image archives it left in the scratch directory.
    async fn sweep_scratch(&self) {
        let Ok(mut dir) = tokio::fs::read_dir(&self.scratch).await else {
            return;
        };
        while let Ok(Some(entry)) = dir.next_entry().await {
            let path = entry.path();
            let name = path.to_string_lossy();
            if name.ends_with(".verify.json")
                && let Err(error) = sweep_verify(self.placement.as_ref(), &path).await
            {
                journal(json!({"event": "stale_verify_failed", "error": format!("{error:#}")}));
            } else if name.ends_with(".tar")
                && let Err(error) = tokio::fs::remove_file(&path).await
            {
                journal(json!({"event": "stale_archive_failed", "error": format!("{error:#}")}));
            }
        }
    }

    /// Fails the claims an earlier owner was building when it stopped (see
    /// [`Placed::interrupted`]) and keeps each record without its claim: the
    /// sandbox itself is deleted before the project's next build, as before.
    /// `false` while one could not be sent (Studio or identity not up yet).
    async fn fail_interrupted(&self) -> bool {
        let Ok(mut dir) = tokio::fs::read_dir(&self.scratch).await else {
            return true;
        };
        let mut done = true;
        while let Ok(Some(entry)) = dir.next_entry().await {
            let path = entry.path();
            if !path.to_string_lossy().ends_with(".sandbox.json") {
                continue;
            }
            let Ok(bytes) = tokio::fs::read(&path).await else {
                continue;
            };
            let Ok(mut placed) = serde_json::from_slice::<Placed>(&bytes) else {
                continue;
            };
            let Some(claim) = placed.interrupted.take() else {
                continue;
            };
            // A refusal means that claim was recorded or claimed again: nothing to fail.
            let event = match self.post(&claim.path, claim.body).await {
                Ok((status, _)) if status.is_success() => "interrupted_recorded",
                Ok(_) => "interrupted_superseded",
                Err(error) => {
                    journal(
                        json!({"event": "interrupted_unsent", "sandbox": placed.name, "error": format!("{error:#}")}),
                    );
                    done = false;
                    continue;
                }
            };
            journal(json!({"event": event, "sandbox": placed.name}));
            if let Ok(bytes) = serde_json::to_vec(&placed) {
                let _ = tokio::fs::write(&path, bytes).await;
            }
        }
        done
    }

    /// Claims and runs builds and trials until the process stops.
    pub async fn run(self) {
        self.sweep_scratch().await;
        // Before the first claim, so this owner's own new claims are never in it.
        let mut interrupted = true;
        loop {
            if interrupted {
                interrupted = !self.fail_interrupted().await;
                if interrupted {
                    tokio::time::sleep(POLL).await;
                    continue;
                }
            }
            match self.next().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    journal(json!({"event": "unavailable", "error": format!("{error:#}")}))
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Claims one build, else one trial, and runs it. `false` when nothing is queued.
    async fn next(&self) -> Result<bool> {
        let targets = self.targets().await?;
        // A build runs on a runtime whose sandboxes can run Docker builds: one
        // that sandbox access configures with the `snapshot-builder` placement.
        let builder = targets
            .runtimes
            .iter()
            .find(|target| target.builder)
            .map(|target| target.runtime);
        let runtimes: Vec<Value> = targets
            .runtimes
            .iter()
            .filter(|target| target.snapshot_prefix.is_some())
            .map(|target| {
                json!({"runtime": runtime_name(target.runtime), "baseImage": target.thread_image})
            })
            .collect();
        if runtimes.is_empty() {
            return Ok(false);
        }
        let request = json!({"runtimes": runtimes});
        let mut claimed = self
            .studio("/internal/project-snapshots/claim", request.clone())
            .await?;
        if claimed["claim"].is_null() {
            claimed = self
                .studio("/internal/project-snapshot-trials/claim", request)
                .await?;
        }
        let claim = &claimed["claim"];
        if claim.is_null() {
            return Ok(false);
        }
        let job = parse_claim(claim)?;
        let target = targets
            .runtimes
            .iter()
            .find(|target| target.runtime == job.runtime)
            .context("claimed runtime has no target")?
            .clone();
        journal(json!({"event": "claimed", "project": job.project,
            "runtime": runtime_name(job.runtime), "work": format!("{:?}", job.work).split([' ', '{']).next()}));
        let mut sources = Sources::default();
        let outcome = match builder {
            Some(builder) => self.build(&job, &target, builder, &mut sources).await,
            None => Ok(Outcome::Failed(
                "No sandbox runtime on this installation can run Docker builds (sandbox access has no snapshot-builder placement).".into(),
            )),
        }
        .unwrap_or_else(|error| {
            Outcome::Failed(format!("The snapshot build could not run: {error:#}"))
        });
        match &job.work {
            Work::Trial { id, claimed_at, .. } => {
                self.record_trial(*id, claimed_at.as_deref(), outcome, sources)
                    .await?
            }
            Work::Build { .. } => {
                self.record_build(&job, &target, &targets, outcome, sources)
                    .await?
            }
        }
        Ok(true)
    }

    async fn record_trial(
        &self,
        id: Uuid,
        claimed_at: Option<&str>,
        outcome: Outcome,
        sources: Sources,
    ) -> Result<()> {
        let (status, log) = match outcome {
            Outcome::Passed(log) => ("passed", log),
            Outcome::None(log) | Outcome::Failed(log) | Outcome::Ready { log, .. } => {
                ("failed", log)
            }
        };
        journal(json!({"event": "trial_recorded", "trial": id, "status": status}));
        self.studio(
            &format!("/internal/project-snapshot-trials/{id}/record"),
            json!({"status": status, "logTail": log, "recipeSha256": sources.trial_recipe,
                   "sources": sources.records, "claimedAt": claimed_at}),
        )
        .await?;
        Ok(())
    }

    async fn record_build(
        &self,
        job: &Job,
        target: &Target,
        targets: &Targets,
        outcome: Outcome,
        sources: Sources,
    ) -> Result<()> {
        let (trigger, claimed_at) = match &job.work {
            Work::Build {
                trigger,
                claimed_at,
                ..
            } => (trigger.as_deref(), claimed_at.as_deref()),
            Work::Trial { .. } => (None, None),
        };
        let fingerprint = sources.fingerprint.unwrap_or_else(|| "unknown".into());
        let commit = sources.commit.unwrap_or_else(|| "0".repeat(40));
        let mut record = match outcome {
            Outcome::None(log) => json!({"status": "none", "logTail": log}),
            Outcome::Failed(log) | Outcome::Passed(log) => {
                json!({"status": "failed", "fingerprint": fingerprint, "sourceCommit": commit, "logTail": log})
            }
            Outcome::Ready { image, log } => json!({"status": "ready", "fingerprint": fingerprint,
                "sourceCommit": commit, "image": image, "baseImage": target.thread_image, "logTail": log}),
        };
        record["projectId"] = json!(job.project);
        record["runtime"] = json!(runtime_name(job.runtime));
        if !sources.records.is_empty() {
            record["sources"] = json!(sources.records);
        }
        if let Some(trigger) = trigger {
            record["trigger"] = json!(trigger);
        }
        if let Some(claimed_at) = claimed_at {
            record["claimedAt"] = json!(claimed_at);
        }
        if !self.record_snapshot(record.clone()).await? {
            journal(
                json!({"event": "superseded", "project": job.project, "runtime": runtime_name(job.runtime), "status": record["status"]}),
            );
            return Ok(());
        }
        journal(
            json!({"event": "recorded", "project": job.project, "status": record["status"], "image": record["image"]}),
        );
        // Another runtime with the same thread image and snapshot repository gets
        // the same snapshot instead of a second build.
        if record["status"] == "ready" {
            for other in targets.runtimes.iter().filter(|other| {
                other.runtime != job.runtime
                    && other.thread_image == target.thread_image
                    && other.snapshot_prefix.is_some()
                    && other.snapshot_prefix == target.snapshot_prefix
            }) {
                let shared = shared_record(&record, other.runtime);
                let event = if self.record_snapshot(shared).await? {
                    "recorded"
                } else {
                    // That runtime runs its own build; its result stands.
                    "superseded"
                };
                journal(
                    json!({"event": event, "project": job.project, "runtime": runtime_name(other.runtime), "shared": true}),
                );
            }
        }
        Ok(())
    }

    /// Runs `job` in a build sandbox.
    async fn build(
        &self,
        job: &Job,
        target: &Target,
        builder: Runtime,
        sources: &mut Sources,
    ) -> Result<Outcome> {
        if job.repositories.is_empty() {
            return Ok(Outcome::None(
                "The project has no repository, so there is no snapshot to build.".into(),
            ));
        }
        if job.repositories.len() > MAX_REPOSITORIES {
            return Ok(Outcome::Failed(format!(
                "The project links {} repositories; a snapshot chains at most {MAX_REPOSITORIES}.",
                job.repositories.len()
            )));
        }
        let authority = Authority {
            runtime: builder,
            actor: SYSTEM_PLACEMENT_ACTOR.into(),
            organization: job.organization.clone(),
            conversation: job.project.to_string(),
        };
        // The build and verify sandboxes an interrupted owner left for this
        // project are deleted first; while one cannot be, the job fails.
        tokio::fs::create_dir_all(&self.scratch).await?;
        sweep_verify(
            self.placement.as_ref(),
            &verify_record(&self.scratch, job.project),
        )
        .await?;
        let placed = self
            .scratch
            .join(format!("{}.sandbox.json", job.project.simple()));
        if let Ok(bytes) = tokio::fs::read(&placed).await
            && let Ok(stale) = serde_json::from_slice::<Placed>(&bytes)
        {
            self.placement
                .delete(&authority, &stale.name, &stale.id)
                .await?;
            journal(
                json!({"event": "stale_deleted", "project": job.project, "sandbox": stale.name}),
            );
        }
        // Placement can fail briefly (a gateway or access restart); retry, with a
        // new name, before recording the build as failed.
        let mut attempt = 0;
        let (name, sandbox) = loop {
            let name = sandbox_name(job.project);
            let create = Create {
                request_id: None,
                name: &name,
                template: BUILDER_TEMPLATE,
                policy: &self.policy,
                // No credential: hosted Kata refuses a placement with one.
                providers: &[],
                command: &["/bin/sleep", "infinity"],
            };
            match self.placement.create(&authority, &create).await {
                Ok(sandbox) => break (name, sandbox),
                Err(error) if attempt < PLACEMENT_RETRIES => {
                    attempt += 1;
                    journal(
                        json!({"event": "placement_retry", "project": job.project, "error": format!("{error:#}")}),
                    );
                    tokio::time::sleep(Duration::from_secs(15)).await;
                }
                Err(error) => return Err(error),
            }
        };
        tokio::fs::write(
            &placed,
            serde_json::to_vec(&Placed {
                name: name.clone(),
                id: sandbox.id.clone(),
                interrupted: Some(interrupted(job)),
            })?,
        )
        .await?;
        journal(json!({"event": "placed", "project": job.project, "sandbox": name}));
        let session = Session {
            builder: self,
            authority: &authority,
            name: &name,
            id: &sandbox.id,
            deadline: Instant::now() + BUILD_TIMEOUT,
            docker: true,
        };
        let result = session.run(job, target, sources).await;
        match self.placement.delete(&authority, &name, &sandbox.id).await {
            Ok(()) => {
                let _ = tokio::fs::remove_file(&placed).await;
            }
            Err(error) => journal(
                json!({"event": "delete_failed", "sandbox": name, "error": format!("{error:#}")}),
            ),
        }
        result
    }

    /// Places `sv-<project>` from the candidate (template `sv-<14 hex>`) on the
    /// target runtime with that runtime's thread policy and no provider,
    /// copies each repository at the built commit into /sandbox/repos, and
    /// runs [`TARGET_CHECK`]. `Err(log)` when a check fails.
    async fn check_on_target(
        &self,
        job: &Job,
        dirs: &[String],
        commits: &[String],
        time: Duration,
    ) -> Result<std::result::Result<String, String>> {
        let deadline = Instant::now() + time;
        let authority = Authority {
            runtime: job.runtime,
            actor: SYSTEM_PLACEMENT_ACTOR.into(),
            organization: job.organization.clone(),
            conversation: job.project.to_string(),
        };
        let policy = match job.runtime {
            Runtime::Docker => &self.thread_policy,
            Runtime::Standard => self
                .standard_thread_policy
                .as_ref()
                .context("the standard runtime has no thread policy")?,
        };
        let record = verify_record(&self.scratch, job.project);
        // Never overwrite the record of a verify sandbox that still exists.
        sweep_verify(self.placement.as_ref(), &record).await?;
        let template = format!("sv-{}", &job.project.simple().to_string()[..14]);
        let name = format!("sv{}", &sandbox_name(job.project)[2..]);
        let sandbox = self
            .placement
            .create(
                &authority,
                &Create {
                    request_id: None,
                    name: &name,
                    template: &template,
                    policy,
                    providers: &[],
                    command: &["/bin/sleep", "infinity"],
                },
            )
            .await
            .context("placing the check on the target runtime")?;
        tokio::fs::create_dir_all(&self.scratch).await?;
        let tracked = tokio::fs::write(
            &record,
            serde_json::to_vec(&PlacedVerify {
                name: name.clone(),
                id: sandbox.id.clone(),
                authority: authority.clone(),
            })?,
        )
        .await;
        if let Err(error) = tracked {
            // Never leave an untracked sandbox behind.
            let _ = self.placement.delete(&authority, &name, &sandbox.id).await;
            return Err(error).context("recording the verify sandbox");
        }
        journal(json!({"event": "target_check", "project": job.project, "sandbox": name}));
        let session = Session {
            builder: self,
            authority: &authority,
            name: &name,
            id: &sandbox.id,
            deadline,
            docker: false,
        };
        let result = session.target_check(job, dirs, commits).await;
        match self.placement.delete(&authority, &name, &sandbox.id).await {
            Ok(()) => {
                let _ = tokio::fs::remove_file(&record).await;
            }
            Err(error) => journal(
                json!({"event": "delete_failed", "sandbox": name, "error": format!("{error:#}")}),
            ),
        }
        result
    }

    /// Hands the archive to sandbox access, which verifies and pushes it.
    async fn upload(
        &self,
        archive: &std::path::Path,
        job: &Job,
        candidate: bool,
    ) -> Result<String> {
        let file = tokio::fs::File::open(archive).await?;
        let size = file.metadata().await?.len();
        let response = self
            .access_http()?
            .post(format!(
                "{}/v1/owner/project-snapshots",
                self.sandbox_access.trim_end_matches('/')
            ))
            .query(&[
                ("runtime", runtime_name(job.runtime)),
                ("project", &job.project.to_string()),
                ("candidate", &candidate.to_string()),
            ])
            .bearer_auth(self.identity.bearer().await?)
            .header(reqwest::header::CONTENT_LENGTH, size)
            .header(reqwest::header::CONTENT_TYPE, "application/x-tar")
            .body(reqwest::Body::from(file))
            .send()
            .await?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("{}", refusal(status, &body));
        }
        body["image"]
            .as_str()
            .map(str::to_owned)
            .context("access returned no image")
    }
}

/// One placed build sandbox and the time left for the job.
struct Session<'a> {
    builder: &'a Builder,
    authority: &'a Authority,
    name: &'a str,
    id: &'a str,
    deadline: Instant,
    /// Whether commands reach the build daemon (the build sandbox).
    docker: bool,
}

impl Session<'_> {
    fn remaining(&self) -> Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .context("the snapshot build ran out of time")
    }

    async fn output(&self, script: &str, args: &[&str]) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let mut command: Vec<String> =
            vec!["/bin/sh".into(), "-c".into(), script.into(), "sh".into()];
        command.extend(args.iter().map(|arg| arg.to_string()));
        if let Some(host) = self.builder.docker_host.as_ref().filter(|_| self.docker) {
            command = [
                vec!["/usr/bin/env".into(), format!("DOCKER_HOST={host}")],
                command,
            ]
            .concat();
        }
        let mut stdout = Vec::new();
        let run = self
            .builder
            .placement
            .run(
                self.authority,
                self.name,
                self.id,
                command,
                self.remaining()?,
                &mut stdout,
                1024 * 1024,
            )
            .await?;
        Ok((run.exit_code, stdout, run.stderr))
    }

    /// [`Self::output`] for a long step: the script runs detached (see
    /// [`stages::DETACH`]) and short polls read its result, so a broken exec
    /// stream only costs a poll. A poll that fails is retried; the step ends
    /// with the session deadline or after [`DETACHED_POLL_FAILURES`] failed
    /// polls in a row.
    async fn detached(
        &self,
        job: &str,
        script: &str,
        args: &[&str],
    ) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let mut launch = vec![job, script];
        launch.extend_from_slice(args);
        let (code, _, stderr) = self.output(stages::DETACH, &launch).await?;
        ensure!(
            code == 0,
            "the build step {job} did not start: {}",
            String::from_utf8_lossy(&stderr)
        );
        let mut failures = 0;
        loop {
            tokio::time::sleep(DETACHED_POLL.min(self.remaining()?)).await;
            match self.output(stages::DETACHED_DONE, &[job]).await {
                Ok((0, _, _)) => return self.output(stages::DETACHED_RESULT, &[job]).await,
                Ok(_) => failures = 0,
                Err(error) if failures + 1 < DETACHED_POLL_FAILURES => {
                    failures += 1;
                    journal(json!({"event": "step_poll_failed", "step": job,
                        "attempt": failures, "error": format!("{error:#}")}));
                }
                Err(error) => {
                    return Err(error.context(format!("the build step {job} stopped answering")));
                }
            }
        }
    }

    async fn log(&self, what: &str, code: i32, stderr: &[u8]) -> Result<String> {
        let (_, log, _) = self
            .output(
                &format!("tail -c {LOG_TAIL} /sandbox/build/out/build.log"),
                &[],
            )
            .await?;
        Ok(format!(
            "{what} (exit {code}).\n{}{}",
            String::from_utf8_lossy(&log),
            String::from_utf8_lossy(stderr)
        ))
    }

    async fn run(&self, job: &Job, target: &Target, sources: &mut Sources) -> Result<Outcome> {
        let base = &target.thread_image;
        ensure!(stages::safe(base), "the thread image reference is invalid");
        // Clone every repository (the trial's at its commit, with its recipe).
        let mut stage_dirs = Vec::new();
        let mut dirs = Vec::new();
        let mut recipes = Vec::new();
        for repository in &job.repositories {
            let dir = stages::directory(&repository.full_name);
            let kind = if repository.provider == "github" {
                "github"
            } else {
                "our_git"
            };
            ensure!(
                stages::safe(&repository.full_name) && stages::safe(&dir),
                "the project repository {} has an unsupported name",
                repository.full_name
            );
            if dirs.contains(&dir) {
                return Ok(Outcome::Failed(format!(
                    "Two linked repositories are named {dir}; each needs its own directory."
                )));
            }
            let (commit, recipe) = match &job.work {
                Work::Trial {
                    repository: id,
                    commit,
                    recipe,
                    ..
                } if *id == repository.repository_id => (
                    commit.clone(),
                    recipe
                        .as_ref()
                        .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes))
                        .unwrap_or_else(|| "-".into()),
                ),
                _ => ("-".into(), "-".into()),
            };
            let (code, stdout, stderr) = self
                .clone_source(
                    job,
                    repository,
                    &dir,
                    &commit,
                    &recipe,
                    "/sandbox/build/repos",
                )
                .await?;
            let cloned = stages::parse_clone(code, &stdout, &stderr)
                .with_context(|| format!("cloning {}", repository.full_name))?;
            let recipe_sha = cloned
                .recipe
                .as_ref()
                .map(|bytes| format!("{:x}", Sha256::digest(bytes)));
            if matches!(&job.work, Work::Trial { repository: id, .. } if *id == repository.repository_id)
            {
                sources.trial_recipe = recipe_sha.clone();
            }
            sources.records.push(json!({
                "repositoryId": repository.repository_id, "fullName": repository.full_name,
                "provider": kind, "commit": cloned.commit, "recipe": cloned.recipe.is_some(),
                "recipeSha256": recipe_sha,
            }));
            sources.commit.get_or_insert(cloned.commit);
            // Every recipe, of a build or a trial, meets the check `system-agent
            // recipe check` and Studio apply before anything is built from it: a
            // recipe merged without a trial is refused here, as a failed build.
            if let Some(refused) = cloned.recipe.as_deref().and_then(refused_recipe) {
                return Ok(Outcome::Failed(format!(
                    "The recipe check refused the recipe of {}:\n{refused}",
                    repository.full_name
                )));
            }
            dirs.push(dir.clone());
            if let Some(recipe) = cloned.recipe {
                stage_dirs.push(dir);
                recipes.push(recipe);
            }
        }
        if stage_dirs.is_empty() {
            let message = "No linked repository has a .system/sandbox.Containerfile at the built commit, so there is no snapshot to build.";
            return Ok(match job.work {
                Work::Trial { .. } => Outcome::Failed(message.into()),
                Work::Build { .. } => Outcome::None(message.into()),
            });
        }
        if let Work::Trial { .. } = job.work
            && sources.trial_recipe.is_none()
        {
            return Ok(Outcome::Failed(
                "The trial's repository has no .system/sandbox.Containerfile at that commit.".into(),
            ));
        }
        // Each stage's fingerprint chains the previous one (the first the base).
        let mut fingerprint = base.clone();
        for (dir, recipe) in stage_dirs.iter().zip(&recipes) {
            let paths = stages::context_paths(&String::from_utf8_lossy(recipe)).map(|mut paths| {
                paths.push(RECIPE.to_owned());
                paths
            });
            let whole = [String::new()];
            let paths = paths.as_deref().unwrap_or(&whole);
            ensure!(
                paths
                    .iter()
                    .all(|path| path.is_empty() || stages::safe(path)),
                "the recipe of {dir} copies a path with unsupported characters"
            );
            let mut args = vec![dir.as_str()];
            args.extend(paths.iter().map(String::as_str));
            let (code, stdout, stderr) = self.output(OBJECTS, &args).await?;
            ensure!(
                code == 0,
                "reading the source of {dir} failed: {}",
                String::from_utf8_lossy(&stderr)
            );
            fingerprint =
                stages::fingerprint(&fingerprint, recipe, &String::from_utf8_lossy(&stdout));
        }
        sources.fingerprint = Some(fingerprint.clone());
        if let Work::Build {
            current: Some(current),
            ..
        } = &job.work
            && current["fingerprint"] == fingerprint.as_str()
            && current["baseImage"] == base.as_str()
            && current["image"].is_string()
        {
            journal(
                json!({"event": "unchanged", "project": job.project, "fingerprint": fingerprint}),
            );
            return Ok(Outcome::Ready {
                image: current["image"].as_str().unwrap_or_default().to_owned(),
                log: "The recipes and the files they copy are unchanged on this base: no image build.".into(),
            });
        }
        for (dir, recipe) in stage_dirs.iter().zip(&recipes) {
            if String::from_utf8_lossy(recipe).contains(GITDEPS_CONTEXT) {
                self.mirror(job, dir).await?;
            }
        }
        let daemon_base = self.daemon_base(job, base).await?;
        journal(json!({"event": "building", "project": job.project, "stages": stage_dirs}));
        let mut args = vec![daemon_base.as_str()];
        args.extend(stage_dirs.iter().map(String::as_str));
        let (code, _, stderr) = self.detached("stages", STAGES, &args).await?;
        if code != 0 {
            let what = match code {
                EXIT_BUILD => "The image build failed",
                EXIT_USER => "A recipe changed the image's user",
                _ => "The build sandbox failed",
            };
            return Ok(Outcome::Failed(self.log(what, code, &stderr).await?));
        }
        if let Some(refusal) = self.protected().await? {
            return Ok(Outcome::Failed(refusal));
        }
        let stage_args: Vec<&str> = stage_dirs.iter().map(String::as_str).collect();
        let (code, stdout, stderr) = self.output(ENVIRONMENTS, &stage_args).await?;
        ensure!(
            code == 0,
            "reading the stages' sandbox.env failed: {}",
            String::from_utf8_lossy(&stderr)
        );
        let merged = match stages::merge_env(&stages::parse_environments(&stdout)?) {
            Ok(merged) => merged,
            Err(error) => return Ok(Outcome::Failed(format!("{error:#}"))),
        };
        let merged = if merged.is_empty() {
            "-".to_owned()
        } else {
            base64::engine::general_purpose::STANDARD.encode(merged)
        };
        let save = matches!(job.work, Work::Build { .. });
        let mut args = vec![merged.as_str(), if save { "save" } else { "check" }];
        args.extend(dirs.iter().map(String::as_str));
        let (code, _, stderr) = self.detached("finish", FINISH, &args).await?;
        if code != 0 {
            let what = match code {
                EXIT_CHECK => "An offline check (/etc/system/sandbox.verify.d, network off) failed",
                EXIT_BUILD => "The image build failed",
                _ => "The build sandbox failed",
            };
            return Ok(Outcome::Failed(self.log(what, code, &stderr).await?));
        }
        let (_, log, _) = self
            .output(
                &format!("tail -c {LOG_TAIL} /sandbox/build/out/build.log"),
                &[],
            )
            .await?;
        let log = String::from_utf8_lossy(&log).into_owned();
        let warnings: String = log
            .lines()
            .filter(|line| line.starts_with("WARNING:"))
            .map(|line| format!("\n{line}"))
            .collect();
        if !save {
            return Ok(Outcome::Passed(format!(
                "Built and checked offline; a trial is not pushed.\n{log}"
            )));
        }
        let archive = self.download(job.project).await?;
        let outcome = self
            .promote(job, target, &archive, &dirs, sources, &warnings)
            .await;
        let _ = tokio::fs::remove_file(&archive).await;
        outcome
    }

    /// The refusal when the built stages change an owner-trusted file of the
    /// thread image or how the sandbox starts (see `snapshot_protect`).
    async fn protected(&self) -> Result<Option<String>> {
        let mut listings = Vec::new();
        for image in ["system-snapshot-base:build", "system-snapshot:staged"] {
            let mut args = vec![image];
            args.extend(snapshot_protect::PROTECTED);
            let (code, stdout, stderr) = self.output(snapshot_protect::LISTING, &args).await?;
            ensure!(
                code == 0,
                "listing the owner-trusted files of {image} failed: {}",
                String::from_utf8_lossy(&stderr)
            );
            listings.push(String::from_utf8_lossy(&stdout).into_owned());
        }
        let changes = snapshot_protect::changes(&listings[0], &listings[1])?;
        if changes.is_empty() {
            return Ok(None);
        }
        journal(json!({"event": "protected_refused", "changes": changes}));
        Ok(Some(format!(
            "A recipe changes owner-trusted files of the thread image, which every member's threads run with their credentials. Remove these steps from the recipe:\n{}",
            changes
                .iter()
                .map(|change| format!("- the snapshot {change}"))
                .collect::<Vec<_>>()
                .join("\n")
        )))
    }

    /// Mirrors the GitHub git dependencies of the stage `dir` for its
    /// `gitdeps` build context.
    async fn mirror(&self, job: &Job, dir: &str) -> Result<()> {
        let (code, stdout, stderr) = self.detached("gitdeps", GIT_DEPENDENCIES, &[dir]).await?;
        ensure!(
            code == 0,
            "reading the git dependencies of {dir} failed: {}",
            String::from_utf8_lossy(&stderr)
        );
        let dependencies = stages::parse_git_dependencies(&stdout);
        if dependencies.is_empty() {
            return Ok(());
        }
        let stdout = self.mirror_bundles(job, dir, &dependencies).await?;
        journal(
            json!({"event": "git_dependencies", "project": job.project, "repository": dir,
            "report": String::from_utf8_lossy(&stdout).lines().collect::<Vec<_>>()}),
        );
        Ok(())
    }

    /// The build daemon's reference to the runtime's thread image: the pinned
    /// reference when the daemon has it, else the image loaded from sandbox
    /// access (see `snapshot_base`).
    async fn daemon_base(&self, job: &Job, thread: &str) -> Result<String> {
        let (code, _, _) = self
            .output(r#"docker image inspect "$1" >/dev/null 2>&1"#, &[thread])
            .await?;
        if code == 0 {
            return Ok(thread.to_owned());
        }
        if let Some(pin) = snapshot_base::pinned(thread) {
            let (code, stdout, _) = self
                .output(
                    snapshot_base::CACHED,
                    &[&snapshot_base::cache_repository(pin)],
                )
                .await?;
            let verified = snapshot_base::Verified::read(&self.builder.scratch, pin).await;
            if code == 0
                && let Some(cached) = snapshot_base::cached(
                    &String::from_utf8_lossy(&stdout),
                    &verified.accepted(pin),
                )
            {
                journal(json!({"event": "base_cached", "project": job.project, "image": cached}));
                return Ok(cached);
            }
        }
        let started = Instant::now();
        let archive = self
            .builder
            .scratch
            .join(format!("{}.base.tar", job.project.simple()));
        // The download, upload and load share the build's deadline.
        let loaded = tokio::time::timeout(self.remaining()?, self.load_base(job, thread, &archive))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("loading the thread image ran out of time")));
        let _ = tokio::fs::remove_file(&archive).await;
        let loaded = loaded?;
        journal(
            json!({"event": "base_loaded", "project": job.project, "image": loaded,
            "seconds": started.elapsed().as_secs()}),
        );
        Ok(loaded)
    }

    async fn load_base(
        &self,
        job: &Job,
        thread: &str,
        archive: &std::path::Path,
    ) -> Result<String> {
        tokio::fs::create_dir_all(&self.builder.scratch).await?;
        self.builder
            .thread_image(job.runtime, archive)
            .await
            .context("sandbox access did not provide the thread image")?;
        let (path, pinned_thread) = (archive.to_path_buf(), thread.to_owned());
        let base =
            tokio::task::spawn_blocking(move || snapshot_base::verify(&path, &pinned_thread))
                .await?
                .context("the thread image archive is refused")?;
        self.upload_file(archive, "/sandbox/build/base.tar").await?;
        let manifest = base.manifest.as_deref().unwrap_or("-");
        let pin = snapshot_base::pinned(thread).context("the thread image is not pinned")?;
        let repository = snapshot_base::cache_repository(pin);
        let (code, stdout, stderr) = self
            .detached(
                "load",
                snapshot_base::LOAD,
                &[&base.config, manifest, &repository],
            )
            .await?;
        ensure!(
            code == 0,
            "loading the thread image into the build daemon failed (exit {code}): {}",
            String::from_utf8_lossy(&stderr)
        );
        snapshot_base::Verified {
            config: base.config,
            manifest: base.manifest,
        }
        .write(&self.builder.scratch, pin)
        .await?;
        Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
    }

    /// Copies a local file into the sandbox in ordered chunks.
    async fn upload_file(&self, local: &std::path::Path, remote: &str) -> Result<()> {
        use tokio::io::AsyncReadExt;
        let placement = &self.builder.placement;
        let command = |offset: u64| -> Vec<String> {
            vec![
                "/bin/sh".into(),
                "-c".into(),
                snapshot_base::APPEND.into(),
                "sh".into(),
                remote.into(),
                offset.to_string(),
            ]
        };
        placement
            .exec(
                self.authority,
                self.name,
                self.id,
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    r#"mkdir -p "$(dirname "$1")" && : > "$1""#.into(),
                    "sh".into(),
                    remote.into(),
                ],
                Vec::new(),
            )
            .await?;
        let mut file = tokio::fs::File::open(local).await?;
        let mut offset = 0u64;
        loop {
            self.remaining()?;
            let mut chunk = Vec::with_capacity(snapshot_base::UPLOAD_CHUNK);
            (&mut file)
                .take(snapshot_base::UPLOAD_CHUNK as u64)
                .read_to_end(&mut chunk)
                .await?;
            if chunk.is_empty() {
                return Ok(());
            }
            let length = chunk.len() as u64;
            placement
                .exec(self.authority, self.name, self.id, command(offset), chunk)
                .await
                .with_context(|| format!("uploading {remote} at {offset} bytes"))?;
            offset += length;
        }
    }

    /// Pushes the archive as the project's candidate, checks the candidate on
    /// the target runtime, and only then pushes it to the served repository.
    async fn promote(
        &self,
        job: &Job,
        target: &Target,
        archive: &std::path::Path,
        dirs: &[String],
        sources: &Sources,
        warnings: &str,
    ) -> Result<Outcome> {
        let refused = |error: anyhow::Error| {
            Outcome::Failed(format!("Sandbox access refused the snapshot: {error:#}"))
        };
        let candidate = match self.builder.upload(archive, job, true).await {
            Ok(candidate) => candidate,
            Err(error) => return Ok(refused(error)),
        };
        self.builder
            .studio(
                "/internal/project-snapshots/candidate",
                json!({"projectId": job.project, "runtime": runtime_name(job.runtime),
                       "image": candidate, "baseImage": target.thread_image}),
            )
            .await?;
        journal(json!({"event": "candidate", "project": job.project, "image": candidate}));
        let commits: Vec<String> = sources
            .records
            .iter()
            .map(|record| record["commit"].as_str().unwrap_or("-").to_owned())
            .collect();
        let checked = self
            .builder
            .check_on_target(job, dirs, &commits, self.remaining()?)
            .await?;
        if let Err(log) = checked {
            return Ok(Outcome::Failed(format!(
                "The check on the target runtime ({}) failed; the candidate {candidate} is not served.\n{log}",
                runtime_name(job.runtime)
            )));
        }
        let image = match self.builder.upload(archive, job, false).await {
            Ok(image) => image,
            Err(error) => return Ok(refused(error)),
        };
        ensure!(
            image.rsplit_once('@').map(|(_, digest)| digest)
                == candidate.rsplit_once('@').map(|(_, digest)| digest),
            "the pushed snapshot {image} is not the checked candidate {candidate}"
        );
        Ok(Outcome::Ready {
            image,
            log: format!(
                "Built, checked offline, checked on the {} runtime as a thread, and pushed.{warnings}\n{}",
                runtime_name(job.runtime),
                checked.unwrap_or_default()
            ),
        })
    }

    /// Fresh copies at the built commits, then [`TARGET_CHECK`].
    async fn target_check(
        &self,
        job: &Job,
        dirs: &[String],
        commits: &[String],
    ) -> Result<std::result::Result<String, String>> {
        for ((repository, dir), commit) in job.repositories.iter().zip(dirs).zip(commits) {
            let (code, stdout, stderr) = self
                .clone_source(job, repository, dir, commit, "-", "/sandbox/repos")
                .await?;
            if let Err(error) = stages::parse_clone(code, &stdout, &stderr) {
                return Ok(Err(format!("cloning {}: {error:#}", repository.full_name)));
            }
        }
        let (code, stdout, stderr) = self.output(TARGET_CHECK, &[]).await?;
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        Ok(if code == 0 { Ok(log) } else { Err(log) })
    }

    /// Copies the build sandbox's image archive to the owner's scratch directory.
    /// A broken exec stream restarts the copy from the start; the file never
    /// outlives a failed download.
    async fn download(&self, project: Uuid) -> Result<PathBuf> {
        let scratch = &self.builder.scratch;
        tokio::fs::create_dir_all(scratch).await?;
        let path = scratch.join(format!("{}.tar", project.simple()));
        download_with_retry(
            &path,
            DOWNLOAD_ATTEMPTS,
            DOWNLOAD_BACKOFF,
            || self.remaining(),
            |path| self.fetch_archive(path),
        )
        .await?;
        Ok(path)
    }

    /// One attempt: streams the image archive into a fresh `path`.
    async fn fetch_archive(&self, path: PathBuf) -> Result<()> {
        let mut file = std::fs::File::create(path)?;
        let run = self
            .builder
            .placement
            .run(
                self.authority,
                self.name,
                self.id,
                vec!["/bin/cat".into(), "/sandbox/build/out/image.tar".into()],
                self.remaining()?,
                &mut file,
                MAX_ARCHIVE,
            )
            .await?;
        file.sync_all()?;
        ensure!(
            run.exit_code == 0,
            "reading the image archive failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        Ok(())
    }
}

/// Runs `attempt` (which writes `path` from the start) up to `attempts` times,
/// pausing `backoff` between tries while `remaining` still allows it. Removes
/// `path` when the last attempt fails, so a partial archive never stays on disk.
async fn download_with_retry<F, Fut>(
    path: &std::path::Path,
    attempts: u32,
    backoff: Duration,
    remaining: impl Fn() -> Result<Duration>,
    mut attempt: F,
) -> Result<()>
where
    F: FnMut(PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let mut tried = 0;
    let result = loop {
        tried += 1;
        let error = match attempt(path.to_owned()).await {
            Ok(()) => break Ok(()),
            Err(error) => error,
        };
        let can_retry = tried < attempts && remaining().is_ok_and(|left| left > backoff);
        journal(json!({
            "event": "archive_download_failed",
            "attempt": tried,
            "retrying": can_retry,
            "error": format!("{error:#}"),
        }));
        if !can_retry {
            break Err(error);
        }
        tokio::time::sleep(backoff).await;
    };
    if result.is_err() {
        let _ = tokio::fs::remove_file(path).await;
    }
    result
}

#[path = "snapshot_bundles.rs"]
mod bundles;

/// A claim from either queue.
/// Whether Studio recorded a build result: `false` on 409 (superseded).
fn recorded(status: reqwest::StatusCode, text: &str) -> Result<bool> {
    if status == reqwest::StatusCode::CONFLICT {
        return Ok(false);
    }
    ensure!(
        status.is_success(),
        "Studio /internal/project-snapshots/record returned {status}: {}",
        text.chars().take(300).collect::<String>()
    );
    Ok(true)
}

/// A ready record copied to another runtime. The other runtime's record has
/// its own claim (or none), so the copy names no claim.
fn shared_record(record: &Value, runtime: Runtime) -> Value {
    let mut shared = record.clone();
    shared["runtime"] = json!(runtime_name(runtime));
    if let Some(fields) = shared.as_object_mut() {
        fields.remove("claimedAt");
    }
    shared
}

fn parse_claim(claim: &Value) -> Result<Job> {
    let repositories: Vec<Repository> =
        serde_json::from_value(claim["repositories"].clone()).context("claim repositories")?;
    let organization = claim["organizationId"]
        .as_str()
        .context("claim organization")?
        .to_owned();
    if let Some(trial) = claim.get("trial") {
        let recipe = claim["recipe"]
            .as_str()
            .map(|encoded| base64::engine::general_purpose::STANDARD.decode(encoded))
            .transpose()?;
        return Ok(Job {
            project: claim["projectId"]
                .as_str()
                .context("claim project")?
                .parse()?,
            organization,
            runtime: serde_json::from_value(trial["runtime"].clone())?,
            repositories,
            work: Work::Trial {
                id: trial["id"].as_str().context("trial id")?.parse()?,
                claimed_at: trial["startedAt"].as_str().map(str::to_owned),
                repository: trial["repositoryId"]
                    .as_str()
                    .context("trial repository")?
                    .to_owned(),
                commit: trial["commit"]
                    .as_str()
                    .filter(|commit| stages::safe(commit))
                    .context("trial commit")?
                    .to_owned(),
                recipe,
            },
        });
    }
    let snapshot = &claim["snapshot"];
    Ok(Job {
        project: snapshot["projectId"]
            .as_str()
            .context("claim project")?
            .parse()?,
        organization,
        runtime: serde_json::from_value(snapshot["runtime"].clone())?,
        repositories,
        work: Work::Build {
            trigger: snapshot["build"]["trigger"].as_str().map(str::to_owned),
            claimed_at: snapshot["build"]["startedAt"].as_str().map(str::to_owned),
            current: snapshot["current"]
                .as_object()
                .map(|_| snapshot["current"].clone()),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minion_owner::placement::Sandbox;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        deleted: Mutex<Vec<(String, String)>>,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl Placement for Recorder {
        async fn sandbox(&self, _: &Authority, _: &str) -> Result<Option<Sandbox>> {
            unimplemented!()
        }
        async fn create(&self, _: &Authority, _: &Create<'_>) -> Result<Sandbox> {
            unimplemented!()
        }
        async fn start(&self, _: &Authority, _: &str, _: &str) -> Result<()> {
            unimplemented!()
        }
        async fn stop(&self, _: &Authority, _: &str, _: &str) -> Result<Sandbox> {
            unimplemented!()
        }
        async fn delete(&self, _: &Authority, name: &str, id: &str) -> Result<()> {
            anyhow::ensure!(!self.fail, "access is down");
            self.deleted.lock().unwrap().push((name.into(), id.into()));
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
            unimplemented!()
        }
        async fn forward(
            &self,
            _: &Authority,
            _: &str,
            _: &str,
            _: u16,
            _: adam::BoxStream<'static, bytes::Bytes>,
        ) -> Result<crate::minion_owner::placement::Inbound> {
            unimplemented!()
        }
    }

    #[tokio::test]
    async fn a_leftover_verify_sandbox_is_deleted_and_its_record_removed() {
        let dir = std::env::temp_dir().join(format!("sv-sweep-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = verify_record(&dir, Uuid::nil());
        assert!(path.to_string_lossy().ends_with(".verify.json"));
        let recorder = Recorder::default();
        // No record: nothing to do.
        assert!(!sweep_verify(&recorder, &path).await.unwrap());
        let record = PlacedVerify {
            name: "sv-abc".into(),
            id: "id-1".into(),
            authority: Authority::default(),
        };
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        // A failed delete keeps the record for the next sweep.
        let down = Recorder {
            fail: true,
            ..Default::default()
        };
        assert!(sweep_verify(&down, &path).await.is_err());
        assert!(path.exists());
        assert!(sweep_verify(&recorder, &path).await.unwrap());
        assert_eq!(
            *recorder.deleted.lock().unwrap(),
            [("sv-abc".to_string(), "id-1".to_string())]
        );
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn claims_and_refusals_are_read() {
        let repositories = json!([{"provider":"our_git","repositoryId":"r","fullName":"o/notes",
            "defaultBranch":"main","remote":"http://git.example/o/notes","sandboxProvider":"our-git-1"}]);
        let trial = parse_claim(
            &json!({"trial":{"id":Uuid::nil(),"runtime":"docker","repositoryId":"r",
            "commit":"a".repeat(40)},"projectId":Uuid::nil(),"organizationId":"org",
            "repositories":repositories,"recipe":"QVJHIEJBU0UK"}),
        )
        .unwrap();
        assert!(
            matches!(&trial.work, Work::Trial { recipe: Some(recipe), .. } if recipe == b"ARG BASE\n")
        );
        assert_eq!(trial.repositories[0].repository_id, "r");
        let build = parse_claim(
            &json!({"snapshot":{"projectId":Uuid::nil(),"runtime":"standard",
            "build":{"trigger":"base","startedAt":"2026-01-01T00:00:00.123456+00:00"},"current":null},"organizationId":"org","repositories":[]}),
        )
        .unwrap();
        assert!(
            matches!(&build.work, Work::Build { current: None, claimed_at: Some(at), .. } if at == "2026-01-01T00:00:00.123456+00:00")
        );
        // An interrupted claim fails only that claim, as a builder problem.
        let failed = interrupted(&build);
        assert_eq!(failed.path, "/internal/project-snapshots/record");
        assert_eq!(failed.body["claimedAt"], "2026-01-01T00:00:00.123456+00:00");
        assert_eq!(failed.body["runtime"], "standard");
        assert!(INTERRUPTED.starts_with("The snapshot build could not run"));
        assert_eq!(interrupted(&trial).body["status"], "failed");
        // A record written before `interrupted` existed still reads.
        let old: Placed = serde_json::from_str(r#"{"name":"sb-x","id":"1"}"#).unwrap();
        assert!(old.interrupted.is_none());
        assert_eq!(
            refusal(
                reqwest::StatusCode::UNPROCESSABLE_ENTITY,
                &json!({"error":{"code":"invalid_snapshot","message":"the snapshot changes how the sandbox starts"}})
            ),
            "422 Unprocessable Entity invalid_snapshot: the snapshot changes how the sandbox starts"
        );
        assert_eq!(
            refusal(
                reqwest::StatusCode::CONFLICT,
                &json!({"error":{"code":"no_snapshot_registry","message":"no_snapshot_registry"}})
            ),
            "409 Conflict no_snapshot_registry"
        );
    }

    #[test]
    fn a_build_refuses_a_recipe_the_check_refuses() {
        let refused =
            refused_recipe(b"ARG BASE\nFROM ubuntu\nENV LD_PRELOAD=/x.so\nWORKDIR /sandbox\n")
                .expect("refused");
        assert!(refused.contains("not-from-base") && refused.contains("changes-runtime"));
        let own = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../.system/sandbox.Containerfile"
        ))
        .unwrap();
        assert_eq!(refused_recipe(&own), None);
    }

    #[test]
    fn superseded_records_are_dropped_and_copies_name_no_claim() {
        assert!(!recorded(reqwest::StatusCode::CONFLICT, "").unwrap());
        assert!(recorded(reqwest::StatusCode::OK, "{}").unwrap());
        assert!(recorded(reqwest::StatusCode::BAD_GATEWAY, "down").is_err());
        let record =
            json!({"runtime":"docker","status":"ready","claimedAt":"2026-01-01T00:00:00Z"});
        let shared = shared_record(&record, Runtime::Standard);
        assert_eq!(shared["runtime"], "standard");
        assert!(shared.get("claimedAt").is_none());
        assert_eq!(record["claimedAt"], "2026-01-01T00:00:00Z");
    }

    #[tokio::test]
    async fn a_download_that_fails_once_is_retried_from_the_start() {
        let dir = std::env::temp_dir().join(format!("sv-dl-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.tar");
        let calls = Mutex::new(0);
        download_with_retry(
            &path,
            3,
            Duration::from_millis(1),
            || Ok(Duration::from_secs(60)),
            |path| {
                let call = {
                    let mut calls = calls.lock().unwrap();
                    *calls += 1;
                    *calls
                };
                async move {
                    if call == 1 {
                        std::fs::write(&path, b"partial-and-longer")?;
                        bail!("stream broke");
                    }
                    std::fs::write(&path, b"whole")?;
                    Ok(())
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(*calls.lock().unwrap(), 2);
        assert_eq!(std::fs::read(&path).unwrap(), b"whole");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_download_that_always_fails_removes_the_partial_file() {
        let dir = std::env::temp_dir().join(format!("sv-dl-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.tar");
        let calls = Mutex::new(0);
        let result = download_with_retry(
            &path,
            3,
            Duration::from_millis(1),
            || Ok(Duration::from_secs(60)),
            |path| {
                *calls.lock().unwrap() += 1;
                async move {
                    std::fs::write(&path, b"partial")?;
                    bail!("stream broke")
                }
            },
        )
        .await;
        assert!(format!("{:#}", result.unwrap_err()).contains("stream broke"));
        assert_eq!(*calls.lock().unwrap(), 3);
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_download_stops_retrying_when_the_deadline_is_near() {
        let dir = std::env::temp_dir().join(format!("sv-dl-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.tar");
        let calls = Mutex::new(0);
        let result = download_with_retry(
            &path,
            3,
            Duration::from_secs(5),
            || Ok(Duration::from_secs(1)),
            |_| {
                *calls.lock().unwrap() += 1;
                async { bail!("stream broke") }
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(*calls.lock().unwrap(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
