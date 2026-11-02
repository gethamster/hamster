//! Host lifecycle owner for thread minions and team workspaces (ADR 0005/0006).
//!
//! System records what each thread or project needs; this owner acts on it:
//! it creates, wakes and stops the provider environment, uploads one
//! generation's binding and derived key, and reports each transition back.
//! It holds the lifecycle bearer and gateway configuration; neither enters a
//! workload. System's generation checks refuse stale or concurrent owners.
mod boot;
mod bundle;
mod config;
mod ingress;
mod model_relay;
mod openshell;
mod presence;
mod relay;
mod state;

use anyhow::{Context, Result, bail};
use config::Config;
use openshell::{Create, OpenShell};
use presence::Presence;
use serde_json::{Value, json};
use state::{Record, Store, workspace_key};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::process::Child;

/// Port the in-sandbox agent serves on.
const AGENT_PORT: u16 = 18785;
const ENTRY: &str = "/usr/local/bin/system-minion-entry";

pub fn main(arguments: &[String]) -> i32 {
    let outcome = Config::parse(arguments).and_then(|config| {
        tokio::runtime::Runtime::new()?.block_on(async { Owner::new(config)?.run().await })
    });
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("minion owner: {error:#}");
            1
        }
    }
}

struct Owner {
    config: Config,
    openshell: OpenShell,
    store: Store,
    http: reqwest::Client,
    forwards: HashMap<String, Forward>,
    relays: HashMap<String, tokio::task::JoinHandle<()>>,
    ingress: Arc<ingress::Ingress>,
    model_broker: bool,
    /// Serving records whose provider presence is not yet established.
    unverified: BTreeSet<String>,
    checked_at: Option<Instant>,
    /// When each record was first seen starting; startup is bounded.
    starting_since: HashMap<String, Instant>,
}

/// A sandbox that has not become Ready within this window is not serving.
const STARTUP_WINDOW: Duration = Duration::from_secs(180);

struct Forward {
    agent: Child,
    relay: Child,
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
    fn new(config: Config) -> Result<Self> {
        let openshell = OpenShell::new(
            config.openshell_cli.clone(),
            config.gateway.clone(),
            Config::openshell_environment(),
            config.identity.clone(),
        )?;
        Ok(Self {
            model_broker: crate::model_broker::owner_config()?.is_some(),
            ingress: Arc::new(ingress::Ingress::new(
                config.system_url.clone(),
                config.vault_dir.clone(),
            )?),
            store: Store::open(&config.root)?,
            openshell,
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(30))
                .build()?,
            forwards: HashMap::new(),
            relays: HashMap::new(),
            unverified: BTreeSet::new(),
            checked_at: None,
            starting_since: HashMap::new(),
            config,
        })
    }

    async fn api(&self, body: Value) -> Result<Value> {
        let url = format!(
            "{}/internal/team/minions/lifecycle",
            self.config.system_url.trim_end_matches('/')
        );
        let response = self
            .http
            .post(url)
            .bearer_auth(self.config.identity.bearer().await?)
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            let detail: String = response
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect();
            bail!("lifecycle {} returned {status}: {detail}", body["action"]);
        }
        Ok(response.json().await?)
    }

    async fn run(mut self) -> Result<()> {
        if self.config.restore {
            // Restoration must not be skipped while the issuer is starting.
            while let Err(error) = self.config.identity.access_token().await {
                self.store
                    .record(json!({"event": "restore_identity_pending",
                    "error": error.to_string()}));
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            self.restore().await;
        }
        loop {
            self.supervise_forwards().await?;
            self.reverify().await;
            match self.api(json!({"action": "pending"})).await {
                Ok(pending) => {
                    for work in pending["work"].as_array().cloned().unwrap_or_default() {
                        if let Err(error) = self.dispatch(&work).await {
                            // System retains the request; the journal keeps the reason.
                            self.store.record(json!({"event": "failed",
                                "action": work["action"], "subject": work.get("threadId").or(work.get("projectId")),
                                "error": format!("{error:#}").chars().take(300).collect::<String>()}));
                        }
                    }
                }
                Err(error) => {
                    // System may be restarting; its durable requests stay pending.
                    self.store.record(json!({"event": "poll_unavailable",
                        "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(self.config.interval_ms)).await;
        }
    }

    async fn dispatch(&mut self, work: &Value) -> Result<()> {
        match text(work, "action")? {
            "provision" => self.provision(work).await,
            "wake" => self.wake(work).await,
            "replace" => self.replace(work).await,
            "stop" => self.stop(work).await,
            "provision_workspace" => self.provision_workspace(work).await,
            "stop_workspace" => self.stop_workspace(work).await,
            "wake_workspace" => self.wake_workspace(work).await,
            other => bail!("unknown lifecycle action {other}"),
        }
    }

    /// The lowest port from `base` not held by any record.
    fn free_port(&self, base: u16) -> u16 {
        let used: Vec<u16> = self
            .store
            .records
            .values()
            .flat_map(|r| [Some(r.port), r.relay_port])
            .flatten()
            .collect();
        (base..).find(|port| !used.contains(port)).unwrap_or(base)
    }

    async fn provision(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        if self.store.records.contains_key(thread) {
            bail!("thread already has a provider record; reconcile explicitly");
        }
        let actor = text(work, "actorId")?;
        let record = Record {
            name: format!("tm-{}", compact(thread)),
            port: self.free_port(self.config.first_port),
            workspace_id: Some(text(work, "workspaceId")?.to_owned()),
            member_id: Some(actor.to_owned()),
            ..Record::default()
        };
        self.store.put(thread, record.clone())?;
        let sandbox = self.create_thread_sandbox(thread, &record, actor).await?;
        self.start_thread(thread, &sandbox, 1).await
    }

    /// Replaces a provider-confirmed lost thread environment (ADR 0010): a new
    /// sandbox under a generation-suffixed name, the next generation, and the
    /// lost record retained. System refuses a stale or concurrent replacement.
    async fn replace(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        let prior = self.store.get(thread)?.clone();
        let lost = text(work, "sandboxId")?;
        if prior.sandbox_id.as_deref() != Some(lost) {
            bail!("System and owner sandbox identities differ");
        }
        let generation = work["generation"].as_i64().context("generation")? + 1;
        // Only replace what the provider still confirms missing.
        if !matches!(self.presence(&prior).await, Presence::Missing(_)) {
            bail!("the recorded sandbox is not confirmed missing; refusing replacement");
        }
        let actor = prior
            .member_id
            .clone()
            .or_else(|| work["actorId"].as_str().map(str::to_owned))
            .context("thread member")?;
        self.unforward(thread).await;
        let retired = serde_json::to_value(Record {
            replaced: vec![],
            ..prior.clone()
        })?;
        let record = Record {
            name: format!("tm-{}-{generation}", compact(thread)),
            port: prior.port,
            workspace_id: prior.workspace_id.clone(),
            member_id: Some(actor.clone()),
            replaced: prior.replaced.iter().cloned().chain([retired]).collect(),
            ..Record::default()
        };
        self.store.put(thread, record.clone())?;
        let sandbox = self.create_thread_sandbox(thread, &record, &actor).await?;
        self.store
            .record(json!({"event": "replaced", "threadId": thread,
            "lostSandboxId": lost, "sandboxId": sandbox, "generation": generation}));
        self.start_thread(thread, &sandbox, generation).await
    }

    async fn create_thread_sandbox(
        &mut self,
        thread: &str,
        record: &Record,
        actor: &str,
    ) -> Result<String> {
        // Coding sessions bill the member who started the thread (ADR 0006).
        let member = format!("claude-sub-{}", compact(actor));
        let subscribed = !self.model_broker && self.openshell.has_provider(&member).await?;
        let providers: Vec<String> = (!self.model_broker)
            .then(|| "vertex-local".to_owned())
            .into_iter()
            .chain(subscribed.then_some(member.clone()))
            .collect();
        let sandbox = self
            .openshell
            .create(&Create {
                name: &record.name,
                image: &self.config.image,
                policy: &self.config.policy,
                providers: &providers,
                command: if self.config.runtime_bundle.is_some() {
                    &["/bin/sleep", "infinity"]
                } else {
                    &[ENTRY]
                },
            })
            .await?;
        let codex = !self.model_broker && boot::codex_auth(&self.config.root, actor).is_file();
        self.store.update(thread, |r| Record {
            sandbox_id: Some(sandbox.id.clone()),
            claude_subscription: subscribed.then_some(member.clone()),
            codex_sign_in: Some(codex),
            ..r
        })?;
        self.store
            .record(json!({"event": "created", "threadId": thread,
            "sandboxName": record.name, "sandboxId": sandbox.id, "image": self.config.image,
            "claudeSubscription": subscribed.then_some(member), "codexSignIn": codex}));
        Ok(sandbox.id)
    }

    async fn wake(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        let record = self.store.get(thread)?.clone();
        let sandbox = record.sandbox_id.as_deref().unwrap_or_default();
        if work["sandboxId"].as_str() != Some(sandbox) {
            bail!("System and owner sandbox identities differ");
        }
        self.openshell.wake(&record.name, sandbox).await?;
        let previous = work["generation"].as_i64().context("generation")?;
        self.store
            .record(json!({"event": "woke", "threadId": thread,
            "sandboxId": sandbox, "previousGeneration": previous, "generation": previous + 1}));
        self.start_thread(thread, sandbox, previous + 1).await
    }

    async fn start_thread(&mut self, thread: &str, sandbox: &str, generation: i64) -> Result<()> {
        let started = std::time::Instant::now();
        let record = self.store.get(thread)?.clone();
        self.forward(thread).await?;
        let activation = self
            .api(
                json!({"action": "activate", "threadId": thread, "generation": generation,
                "sandboxId": sandbox, "sandboxName": record.name,
                "routeUrl": format!("http://127.0.0.1:{}/", record.port)}),
            )
            .await?;
        // A sandbox without the member's Codex sign-in receives it once: on a fresh
        // sandbox, or on a later boot after the member connected it.
        let codex = (record.binding_id.is_none() || record.codex_sign_in != Some(true))
            .then(|| {
                boot::codex_auth(
                    &self.config.root,
                    record.member_id.as_deref().unwrap_or("-"),
                )
            })
            .filter(|path| path.is_file());
        let binding = boot::Binding::thread(&activation, sandbox, &record.name, generation)?;
        self.boot(&record.name, &binding, &activation, codex.as_deref())
            .await?;
        self.start_relay(thread, &binding.binding_id, generation)?;
        boot::healthy(&self.http, record.port, 240).await?;
        self.api(json!({"action": "ready", "threadId": thread, "generation": generation}))
            .await?;
        self.store.update(thread, |r| Record {
            sandbox_id: Some(sandbox.to_owned()),
            generation: Some(generation),
            binding_id: Some(binding.binding_id.clone()),
            codex_sign_in: Some(r.codex_sign_in == Some(true) || codex.is_some()),
            ..r
        })?;
        self.store.record(
            json!({"event": "ready", "threadId": thread, "codexSignIn": codex.is_some(), "sandboxName": record.name,
            "sandboxId": sandbox, "generation": generation, "bindingId": binding.binding_id,
            "seconds": started.elapsed().as_secs_f64()}),
        );
        Ok(())
    }

    async fn stop(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        let generation = work["generation"].as_i64().context("generation")?;
        let record = self.store.get(thread)?.clone();
        let sandbox = record.sandbox_id.clone().context("no recorded sandbox")?;
        self.api(json!({"action": "acknowledge", "threadId": thread, "generation": generation}))
            .await?;
        self.unforward(thread).await;
        let stopped = self.openshell.stop(&record.name, &sandbox).await?;
        let receipt = self
            .api(
                json!({"action": "stopped", "threadId": thread, "generation": generation,
                "sandboxId": sandbox}),
            )
            .await?;
        self.store.record(
            json!({"event": "stopped", "threadId": thread, "sandboxId": sandbox,
            "generation": generation, "phase": stopped.phase,
            "draftCheckpoint": receipt["draftCheckpoint"]}),
        );
        Ok(())
    }

    async fn boot(
        &self,
        name: &str,
        binding: &boot::Binding,
        activation: &Value,
        codex: Option<&std::path::Path>,
    ) -> Result<()> {
        let files = boot::prepare(&self.config, binding, activation, codex)?;
        if let Some(path) = &self.config.runtime_bundle {
            let bundle = bundle::prepare(path, &self.config.root)?;
            for (path, destination) in bundle.uploads()? {
                self.openshell.upload(name, &path, &destination).await?;
            }
        }
        // The ready marker is uploaded last; the entry consumes this boot once.
        let (ready, rest) = files.names().split_last().context("boot files")?;
        for file in rest {
            let remote = format!("/sandbox/.system-minion/boot/{file}");
            self.openshell
                .upload(name, &files.path(file), &remote)
                .await?;
        }
        // A thread minion starts with the published knowledge tree at its delegation's bound
        // revision (ADR 0008). A directory upload lands inside the destination directory.
        if let Some(thread) = binding.thread_id() {
            let bundle = self
                .api(json!({"action": "thread_knowledge", "threadId": thread}))
                .await?;
            if boot::write_knowledge(&files, &bundle)? {
                self.openshell
                    .upload(
                        name,
                        &files.path("knowledge"),
                        "/sandbox/.system-minion/boot/",
                    )
                    .await?;
            }
        }
        self.openshell
            .upload(
                name,
                &files.path(ready),
                &format!("/sandbox/.system-minion/boot/{ready}"),
            )
            .await?;
        if self.config.runtime_bundle.is_some() {
            self.openshell
                .start_bundle(name, binding.thread_id().is_some())
                .await?;
        }
        Ok(())
    }

    /// One team knowledge workspace per project, serving Chief sessions (ADR 0006).
    async fn provision_workspace(&mut self, work: &Value) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        let generation = work["generation"].as_i64().context("generation")? + 1;
        let prior = self.store.records.get(&key).cloned();
        if prior
            .as_ref()
            .is_some_and(|record| record.sandbox_id.is_some())
            && work["replacing"].is_null()
        {
            bail!("workspace already has a provider record; reconcile explicitly");
        }
        if let Some(sandbox) = prior.as_ref().and_then(|p| p.sandbox_id.clone()) {
            // A lost agent in a surviving sandbox boots its next generation in
            // place, keeping its identity and drafts.
            match self.wake_workspace_in_place(&key, &sandbox).await {
                Ok(()) => return self.boot_workspace(project, &sandbox, generation).await,
                Err(error) => self.store.record(json!({"event": "workspace_in_place_unavailable",
                    "projectId": project, "error": format!("{error:#}").chars().take(200).collect::<String>()})),
            }
        }
        self.create_workspace(project, prior, generation).await
    }

    /// Stop an idle workspace (ADR 0007). Each Chief conversation's draft tree is
    /// already durable in System, so compute can stop without a sandbox handshake.
    async fn stop_workspace(&mut self, work: &Value) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        let generation = work["generation"].as_i64().context("generation")?;
        let record = self.store.get(&key)?.clone();
        let sandbox = record.sandbox_id.clone().context("no recorded sandbox")?;
        if work["sandboxId"].as_str() != Some(sandbox.as_str()) {
            bail!("System and owner workspace identities differ");
        }
        self.api(
            json!({"action": "workspace_acknowledge", "projectId": project,
            "generation": generation}),
        )
        .await?;
        self.unforward(&key).await;
        // A sandbox that is already gone counts as stopped; waking replaces it.
        let phase = match self.openshell.stop(&record.name, &sandbox).await {
            Ok(stopped) => stopped.phase,
            Err(_) if self.openshell.sandbox(&record.name).await.is_err() => "missing".into(),
            Err(error) => return Err(error),
        };
        self.api(json!({"action": "workspace_stopped", "projectId": project,
            "generation": generation}))
            .await?;
        self.store
            .record(json!({"event": "workspace_stopped", "projectId": project,
            "sandboxId": sandbox, "generation": generation, "phase": phase}));
        Ok(())
    }

    /// Wake a stopped workspace in place on a recorded request: same sandbox and
    /// files, next generation, fresh binding key.
    async fn wake_workspace(&mut self, work: &Value) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        let record = self.store.get(&key)?.clone();
        let sandbox = record.sandbox_id.clone().context("no recorded sandbox")?;
        if work["sandboxId"].as_str() != Some(sandbox.as_str()) {
            bail!("System and owner workspace identities differ");
        }
        let generation = work["generation"].as_i64().context("generation")? + 1;
        if let Err(error) = self.wake_workspace_in_place(&key, &sandbox).await {
            // The sleeping sandbox is gone: replace it. Drafts restore from checkpoints.
            self.store.record(json!({"event": "workspace_replacing", "projectId": project,
                "sandboxId": sandbox, "error": format!("{error:#}").chars().take(200).collect::<String>()}));
            let prior = self.store.records.get(&key).cloned();
            return self.create_workspace(project, prior, generation).await;
        }
        self.store
            .record(json!({"event": "workspace_woke", "projectId": project,
            "sandboxId": sandbox, "generation": generation}));
        self.boot_workspace(project, &sandbox, generation).await
    }

    async fn wake_workspace_in_place(&mut self, key: &str, sandbox: &str) -> Result<()> {
        let record = self.store.get(key)?.clone();
        // A workspace created before the model key existed lacks the provider.
        if !self.model_broker
            && record.model_provider != Some(true)
            && self.openshell.has_provider("vertex-local").await?
        {
            self.openshell
                .ensure_attached(&record.name, "vertex-local")
                .await?;
            self.openshell.restart(&record.name, sandbox).await?;
            self.store.update(key, |r| Record {
                model_provider: Some(true),
                ..r
            })?;
            self.store
                .record(json!({"event": "workspace_provider_attached",
                "sandboxName": record.name, "provider": "vertex-local"}));
        }
        self.openshell.wake(&record.name, sandbox).await
    }

    async fn create_workspace(
        &mut self,
        project: &str,
        prior: Option<Record>,
        generation: i64,
    ) -> Result<()> {
        let key = workspace_key(project);
        let image = self
            .config
            .workspace_image
            .clone()
            .context("--workspace-image is required for team workspaces")?;
        let policy = self
            .config
            .workspace_policy
            .clone()
            .context("--workspace-policy is required for team workspaces")?;
        // A failed or uncertain launch leaves the intended name and port in the
        // journal. Retry that allocation, reconciling a sandbox the launch created.
        let uncertain = prior
            .as_ref()
            .is_some_and(|record| record.sandbox_id.is_none());
        let record =
            if let Some(record) = prior.as_ref().filter(|record| record.sandbox_id.is_none()) {
                record.clone()
            } else {
                let replaced = match &prior {
                    Some(prior) => {
                        self.unforward(&key).await;
                        let retired = serde_json::to_value(Record {
                            replaced: vec![],
                            ..prior.clone()
                        })?;
                        prior.replaced.iter().cloned().chain([retired]).collect()
                    }
                    None => vec![],
                };
                let suffix = prior
                    .as_ref()
                    .map(|_| format!("-{generation}"))
                    .unwrap_or_default();
                Record {
                    name: format!("tw-{}{suffix}", compact(project)),
                    port: self.free_port(self.config.first_port + 40),
                    kind: Some("workspace".into()),
                    replaced,
                    model_provider: Some(
                        !self.model_broker && self.openshell.has_provider("vertex-local").await?,
                    ),
                    ..Record::default()
                }
            };

        self.store.put(&key, record.clone())?;
        let providers: Vec<String> = (!self.model_broker)
            .then(|| "vertex-local".to_owned())
            .into_iter()
            .collect();
        // ADR 0010: reconcile an uncertain launch before retrying. Only this owner's
        // journaled, unrecorded allocation is reconciled; any other name collision
        // still fails explicitly in `create`.
        let launched = if uncertain {
            let lookup = self
                .openshell
                .sandbox(&record.name)
                .await
                .map_err(|error| format!("{error:#}"));
            match presence::classify(None, lookup.clone()) {
                Presence::Missing(_) => None,
                Presence::Unknown(error) => bail!("cannot reconcile the earlier launch: {error}"),
                _ => {
                    let found = lookup.map_err(anyhow::Error::msg)?;
                    self.openshell.wake(&record.name, &found.id).await?;
                    self.store
                        .record(json!({"event": "workspace_launch_reconciled",
                        "projectId": project, "sandboxName": record.name, "sandboxId": found.id}));
                    Some(found)
                }
            }
        } else {
            None
        };
        let sandbox = match launched {
            Some(sandbox) => sandbox,
            None => {
                self.openshell
                    .create(&Create {
                        name: &record.name,
                        image: &image,
                        policy: &policy,
                        providers: &providers,
                        command: if self.config.runtime_bundle.is_some() {
                            &["/bin/sleep", "infinity"]
                        } else {
                            &[ENTRY, "/usr/local/bin/system-agent"]
                        },
                    })
                    .await?
            }
        };
        self.store.update(&key, |r| Record {
            sandbox_id: Some(sandbox.id.clone()),
            ..r
        })?;
        self.store
            .record(json!({"event": "workspace_created", "projectId": project,
            "sandboxName": record.name, "sandboxId": sandbox.id, "image": image}));
        self.boot_workspace(project, &sandbox.id, generation).await
    }

    async fn boot_workspace(
        &mut self,
        project: &str,
        sandbox: &str,
        generation: i64,
    ) -> Result<()> {
        let key = workspace_key(project);
        let started = std::time::Instant::now();
        let record = self.store.get(&key)?.clone();
        self.forward(&key).await?;
        let activation = self
            .api(json!({"action": "workspace_activate", "projectId": project,
                "generation": generation, "sandboxId": sandbox, "sandboxName": record.name,
                "routeUrl": format!("http://127.0.0.1:{}/", record.port)}))
            .await?;
        let binding =
            boot::Binding::workspace(&activation, project, sandbox, &record.name, generation)?;
        self.boot(&record.name, &binding, &activation, None).await?;
        self.start_relay(&key, &binding.binding_id, generation)?;
        boot::healthy(&self.http, record.port, 240).await?;
        self.api(
            json!({"action": "workspace_ready", "projectId": project, "generation": generation}),
        )
        .await?;
        self.store.update(&key, |r| Record {
            sandbox_id: Some(sandbox.to_owned()),
            generation: Some(generation),
            binding_id: Some(binding.binding_id.clone()),
            ..r
        })?;
        self.store
            .record(json!({"event": "workspace_ready", "projectId": project,
            "sandboxName": record.name, "sandboxId": sandbox, "generation": generation,
            "bindingId": binding.binding_id, "seconds": started.elapsed().as_secs_f64()}));
        Ok(())
    }

    /// Restarted owner: re-establish forwards for generations still serving,
    /// report provider-confirmed loss, and keep checking anything the provider
    /// could not yet answer for (ADR 0010).
    async fn restore(&mut self) {
        let keys: Vec<String> = self
            .store
            .records
            .iter()
            .filter(|(_, r)| r.generation.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            if !self.reconcile(&key, "owner restart").await {
                self.unverified.insert(key);
            }
        }
    }

    /// Re-asks the provider about unverified records at most every five seconds.
    async fn reverify(&mut self) {
        if self.unverified.is_empty()
            || self
                .checked_at
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        self.checked_at = Some(Instant::now());
        for key in std::mem::take(&mut self.unverified) {
            if !self.reconcile(&key, "retry").await {
                self.unverified.insert(key);
            }
        }
    }

    async fn presence(&self, record: &Record) -> Presence {
        let lookup = self
            .openshell
            .sandbox(&record.name)
            .await
            .map_err(|error| format!("{error:#}"));
        presence::classify(record.sandbox_id.as_deref(), lookup)
    }

    /// Establishes one serving record's state; true when nothing is left to check.
    async fn reconcile(&mut self, key: &str, cause: &str) -> bool {
        let Some(record) = self.store.records.get(key).cloned() else {
            return true;
        };
        let Some(generation) = record.generation else {
            return true;
        };
        let observed = self.presence(&record).await;
        if !matches!(observed, Presence::Starting(_)) {
            self.starting_since.remove(key);
        }
        match observed {
            Presence::Missing(reason) => self.report_lost(key, &record, generation, reason).await,
            Presence::Unknown(error) => {
                self.store
                    .record(json!({"event": "presence_unknown", "subject": key,
                    "generation": generation, "cause": cause, "error": error}));
                false
            }
            Presence::Starting(phase) => {
                let since = *self
                    .starting_since
                    .entry(key.to_owned())
                    .or_insert_with(Instant::now);
                if since.elapsed() < STARTUP_WINDOW {
                    self.store
                        .record(json!({"event": "presence_starting", "subject": key,
                        "generation": generation, "cause": cause, "phase": phase}));
                    return false;
                }
                // Present but never serving: a workspace is replaced; a thread is held
                // for explicit recovery because its sandbox is not confirmed missing.
                self.starting_since.remove(key);
                let reason = format!("sandbox stayed {phase} beyond the startup window");
                if record.is_workspace() {
                    self.report_lost(key, &record, generation, &reason).await
                } else {
                    self.report_unserving_thread(key, generation, &reason).await
                }
            }
            // System's suspension and wake records own a stopped environment.
            Presence::Stopped => true,
            Presence::Ready => {
                if let Err(error) = self.forward(key).await {
                    self.store.record(json!({"event": "forward_pending", "subject": key,
                        "cause": cause, "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                    return false;
                }
                if let Some(binding) = &record.binding_id {
                    let _ = self.start_relay(key, binding, generation);
                }
                if record.is_workspace()
                    && boot::healthy(&self.http, record.port, 20).await.is_err()
                {
                    return self
                        .report_lost(key, &record, generation, "workspace agent not serving")
                        .await;
                }
                true
            }
        }
    }

    /// Holds a thread whose sandbox exists but never served: System revokes the
    /// generation and blocks the work for explicit recovery (no automatic replacement).
    async fn report_unserving_thread(&mut self, key: &str, generation: i64, reason: &str) -> bool {
        self.unforward(key).await;
        match self
            .api(
                json!({"action": "lost", "threadId": key, "generation": generation,
                "reason": reason}),
            )
            .await
        {
            Ok(_) => {
                self.store
                    .record(json!({"event": "thread_unserving", "subject": key,
                    "generation": generation, "reason": reason}));
                true
            }
            Err(error) if format!("{error:#}").contains("409") => true,
            Err(error) => {
                self.store.record(json!({"event": "recovery_pending", "subject": key,
                    "generation": generation, "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                false
            }
        }
    }

    /// Records loss with System, which fences the generation and revokes its key.
    /// System then requests a replacement: `provision_workspace` for a workspace,
    /// `replace` for a thread. True once System holds the outcome.
    async fn report_lost(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
        reason: &str,
    ) -> bool {
        self.unforward(key).await;
        let (event, body) = match key.strip_prefix("workspace:") {
            Some(project) => (
                "workspace_lost",
                json!({"action": "workspace_lost", "projectId": project,
                    "generation": generation, "reason": reason}),
            ),
            None => (
                "thread_lost",
                // The owner reports only provider-confirmed thread loss, which
                // asks System for one replacement generation.
                json!({"action": "lost", "threadId": key, "generation": generation,
                    "reason": reason, "confirmed": true}),
            ),
        };
        match self.api(body).await {
            Ok(_) => {
                self.store.record(json!({"event": event, "subject": key,
                    "sandboxId": record.sandbox_id, "generation": generation, "reason": reason}));
                true
            }
            // A newer generation or an already recorded loss: System holds the outcome.
            Err(error) if format!("{error:#}").contains("409") => {
                self.store
                    .record(json!({"event": "loss_already_recorded", "subject": key,
                    "generation": generation}));
                true
            }
            Err(error) => {
                self.store.record(json!({"event": "recovery_pending", "subject": key,
                    "generation": generation, "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                false
            }
        }
    }

    async fn forward(&mut self, key: &str) -> Result<()> {
        let record = self.store.get(key)?.clone();
        boot::stop_recorded_forward(&record);
        if let Some(mut forward) = self.forwards.remove(key) {
            let _ = forward.agent.start_kill();
            let _ = forward.relay.start_kill();
        }
        let log = self
            .config
            .root
            .join(format!("forward-{}.log", record.name));
        let mut child = self
            .openshell
            .forward(&record.name, AGENT_PORT, record.port, &log)
            .await?;
        let pid = child.id();
        let relay_port = record.relay_port.unwrap_or_else(|| self.free_port(19000));
        let relay = match self
            .openshell
            .forward(
                &record.name,
                crate::system_relay::PORT,
                relay_port,
                &self.config.root.join(format!("relay-{}.log", record.name)),
            )
            .await
        {
            Ok(relay) => relay,
            Err(error) => {
                let _ = child.start_kill();
                return Err(error);
            }
        };
        let relay_pid = relay.id();
        self.forwards.insert(
            key.to_owned(),
            Forward {
                agent: child,
                relay,
            },
        );
        self.store.update(key, |r| Record {
            forward_pid: pid,
            relay_port: Some(relay_port),
            relay_forward_pid: relay_pid,
            ..r
        })
    }

    fn start_relay(&mut self, key: &str, binding: &str, generation: i64) -> Result<()> {
        if let Some(task) = self.relays.remove(key) {
            task.abort();
        }
        let mut record = self.store.get(key)?.clone();
        record.binding_id = Some(binding.to_owned());
        record.generation = Some(generation);
        let task = relay::start(
            &record,
            self.config.system_url.clone(),
            self.config.identity.clone(),
            self.ingress.clone(),
        )?;
        self.relays.insert(key.to_owned(), task);
        Ok(())
    }

    async fn unforward(&mut self, key: &str) {
        if let Some(task) = self.relays.remove(key) {
            task.abort();
        }
        if let Some(mut forward) = self.forwards.remove(key) {
            let _ = forward.agent.kill().await;
            let _ = forward.relay.kill().await;
        } else if let Some(record) = self.store.records.get(key) {
            // A previous owner process may have exited; stop only its exact forward.
            boot::stop_recorded_forward(record);
        }
    }

    /// Restarts a forward whose process exited while its generation still serves.
    async fn supervise_forwards(&mut self) -> Result<()> {
        let exited: Vec<String> = self
            .forwards
            .iter_mut()
            .filter_map(|(key, forward)| {
                (matches!(forward.agent.try_wait(), Ok(Some(_)))
                    || matches!(forward.relay.try_wait(), Ok(Some(_))))
                .then(|| key.clone())
            })
            .collect();
        for key in exited {
            // A failed gateway must have time to recover before another pair
            // of forwards is opened (and before its rate limit is retried).
            tokio::time::sleep(Duration::from_secs(5)).await;
            self.store
                .record(json!({"event": "forward_restarted", "subject": key}));
            // An exited forward may mean the sandbox is gone: ask the provider
            // instead of failing the owner or reopening a forward to nothing.
            if let Some(mut forward) = self.forwards.remove(&key) {
                let _ = forward.agent.start_kill();
                let _ = forward.relay.start_kill();
            }
            if !self.reconcile(&key, "forward exited").await {
                self.unverified.insert(key);
            }
        }
        Ok(())
    }
}
