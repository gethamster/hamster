//! Host lifecycle owner for thread minions and team workspaces (ADR 0005/0006).
//!
//! System records what each thread or project needs; this owner acts on it:
//! it creates, wakes and stops the provider environment, uploads one
//! generation's binding and derived key, and reports each transition back.
//! It holds the lifecycle bearer and gateway configuration; neither enters a
//! workload. System's generation checks refuse stale or concurrent owners.
mod backoff;
mod boot;
mod config;
mod ingress;
mod model_relay;
mod placement;
mod presence;
mod relay;
mod route;
mod sandbox_access;
mod state;
mod tunnel;

use anyhow::{Context, Result, bail};
use config::Config;
use placement::{Authority, Create, Placement, SYSTEM_PLACEMENT_ACTOR};
use presence::Presence;
use serde_json::{Value, json};
use state::{Record, Store, workspace_key};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

/// Port the in-sandbox agent serves on.
const AGENT_PORT: u16 = 18785;
const ENTRY: &str = "/usr/local/bin/system-minion-entry";

pub fn main(arguments: &[String]) -> i32 {
    let outcome = Config::parse(arguments).and_then(|config| {
        tokio::runtime::Runtime::new()?.block_on(async { Owner::new(config).await?.run().await })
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
    placement: Arc<dyn Placement>,
    store: Store,
    http: reqwest::Client,
    tunnels: HashMap<String, [JoinHandle<()>; 2]>,
    relays: HashMap<String, JoinHandle<()>>,
    ingress: Arc<ingress::Ingress>,
    routes: route::Routes,
    model_broker: bool,
    /// Serving records whose provider presence is not yet established.
    unverified: BTreeSet<String>,
    /// Paces provider re-checks of each unverified record.
    presence_backoff: backoff::Backoff,
    /// When serving records were last swept for provider loss or failure.
    swept_at: Option<Instant>,
    /// When each record was first seen starting; startup is bounded.
    starting_since: HashMap<String, Instant>,
    /// Paces retries of failed work per thread or project.
    backoff: backoff::Backoff,
}

/// A sandbox that has not become Ready within this window is not serving.
const STARTUP_WINDOW: Duration = Duration::from_secs(180);
/// How often serving records are checked for provider loss or terminal failure.
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// Loss and terminal failure are recovered from the periodic sweep.
fn needs_recovery(presence: &Presence) -> bool {
    matches!(presence, Presence::Missing(_) | Presence::Failed(_))
}

fn text<'a>(work: &'a Value, field: &str) -> Result<&'a str> {
    work[field]
        .as_str()
        .with_context(|| format!("pending work omitted {field}"))
}

fn compact(id: &str) -> String {
    id.chars().filter(|c| *c != '-').take(12).collect()
}

/// The Studio authorization context for a thread's environment.
fn thread_authority(work: &Value) -> Result<Authority> {
    Ok(Authority {
        actor: text(work, "actorId")?.to_owned(),
        organization: text(work, "organizationId")?.to_owned(),
        conversation: text(work, "conversationId")?.to_owned(),
    })
}

/// A team workspace belongs to its project; System itself places it.
fn workspace_authority(work: &Value) -> Result<Authority> {
    Ok(Authority {
        actor: SYSTEM_PLACEMENT_ACTOR.to_owned(),
        organization: text(work, "organizationId")?.to_owned(),
        conversation: text(work, "projectId")?.to_owned(),
    })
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
        let audience =
            std::env::var("ADAM_STUDIO_SERVICE_AUDIENCE").unwrap_or_else(|_| "adam-studio".into());
        let listen = config.ingress_listen;
        let served = routes.clone();
        tokio::spawn(async move {
            if let Err(error) = route::serve(listen, served, audience).await {
                eprintln!("minion owner: ingress stopped: {error:#}");
                std::process::exit(1);
            }
        });
        Ok(Self {
            model_broker: crate::model_broker::owner_config()?.is_some(),
            ingress: Arc::new(ingress::Ingress::new(
                config.system_url.clone(),
                config.vault_dir.clone(),
            )?),
            store: Store::open(&config.root)?,
            placement: Arc::new(placement),
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(30))
                .build()?,
            tunnels: HashMap::new(),
            relays: HashMap::new(),
            routes,
            unverified: BTreeSet::new(),
            presence_backoff: backoff::Backoff::default(),
            swept_at: None,
            starting_since: HashMap::new(),
            backoff: backoff::Backoff::default(),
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
        // Restoration must not be skipped while the issuer is starting.
        while let Err(error) = self.config.identity.access_token().await {
            self.store
                .record(json!({"event": "restore_identity_pending",
                "error": error.to_string()}));
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        self.restore().await;
        loop {
            self.reverify().await;
            self.sweep().await;
            match self.api(json!({"action": "pending"})).await {
                Ok(pending) => {
                    for work in pending["work"].as_array().cloned().unwrap_or_default() {
                        let subject = work
                            .get("threadId")
                            .or(work.get("projectId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        if !self.backoff.ready(&subject, Instant::now()) {
                            continue;
                        }
                        match self.dispatch(&work).await {
                            Ok(()) => self.backoff.succeeded(&subject),
                            Err(error) => {
                                let retry = self.backoff.failed(&subject, Instant::now());
                                // System retains the request; the journal keeps the reason.
                                self.store.record(json!({"event": "failed",
                                    "action": work["action"], "subject": subject,
                                    "retryAfterMs": retry.as_millis() as u64,
                                    "error": format!("{error:#}").chars().take(300).collect::<String>()}));
                            }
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
            "retire" => self.retire(work).await,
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
        let authority = thread_authority(work)?;
        let record = Record {
            name: format!("tm-{}", compact(thread)),
            port: self.free_port(self.config.first_port),
            workspace_id: Some(text(work, "workspaceId")?.to_owned()),
            member_id: Some(authority.actor.clone()),
            authority: Some(authority),
            ..Record::default()
        };
        self.store.put(thread, record.clone())?;
        let sandbox = self.create_thread_sandbox(thread, &record, work).await?;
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
        let authority = match prior.authority.clone() {
            Some(authority) => authority,
            None => thread_authority(work)?,
        };
        self.unforward(thread).await;
        let retired = serde_json::to_value(Record {
            replaced: vec![],
            ..prior.clone()
        })?;
        let record = Record {
            name: format!("tm-{}-{generation}", compact(thread)),
            port: prior.port,
            relay_port: prior.relay_port,
            workspace_id: prior.workspace_id.clone(),
            member_id: Some(authority.actor.clone()),
            authority: Some(authority),
            replaced: prior.replaced.iter().cloned().chain([retired]).collect(),
            ..Record::default()
        };
        self.store.put(thread, record.clone())?;
        let sandbox = self.create_thread_sandbox(thread, &record, work).await?;
        self.store
            .record(json!({"event": "replaced", "threadId": thread,
            "lostSandboxId": lost, "sandboxId": sandbox, "generation": generation}));
        self.start_thread(thread, &sandbox, generation).await
    }

    fn selected_model_providers(&self, work: &Value) -> Vec<String> {
        if self.model_broker {
            return Vec::new();
        }
        work["modelProviders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    async fn create_thread_sandbox(
        &mut self,
        thread: &str,
        record: &Record,
        work: &Value,
    ) -> Result<String> {
        let authority = record.authority.clone().context("thread authority")?;
        // Coding sessions bill the member who started the thread (ADR 0006).
        // Studio records whether the member saved a subscription; access and
        // Studio authorize attaching it to this actor's thread only.
        let member = format!("claude-sub-{}", compact(&authority.actor));
        let subscribed = !self.model_broker && work["claudeSubscription"].as_bool() == Some(true);
        let providers: Vec<String> = self
            .model_provider()
            .into_iter()
            .chain(subscribed.then_some(member.clone()))
            .chain(self.selected_model_providers(work))
            .collect();
        let sandbox = self
            .placement
            .create(
                &authority,
                &Create {
                    name: &record.name,
                    template: placement::THREAD_TEMPLATE,
                    policy: &self.config.policy,
                    providers: &providers,
                    command: &[ENTRY],
                },
            )
            .await?;
        self.store.update(thread, |r| Record {
            sandbox_id: Some(sandbox.id.clone()),
            claude_subscription: subscribed.then_some(member.clone()),
            ..r
        })?;
        self.store
            .record(json!({"event": "created", "threadId": thread,
            "sandboxName": record.name, "sandboxId": sandbox.id, "template": placement::THREAD_TEMPLATE,
            "claudeSubscription": subscribed.then_some(member)}));
        Ok(sandbox.id)
    }

    async fn wake(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        let record = self.store.get(thread)?.clone();
        let sandbox = record.sandbox_id.as_deref().unwrap_or_default();
        if work["sandboxId"].as_str() != Some(sandbox) {
            bail!("System and owner sandbox identities differ");
        }
        self.placement
            .start(&self.authority(thread)?, &record.name, sandbox)
            .await?;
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
                "routeUrl": route::url(&self.config.ingress_url, &record.name)}),
            )
            .await?;
        let binding = boot::Binding::thread(&activation, sandbox, &record.name, generation)?;
        let (verify_key, principal) = boot::verifier(&activation)?;
        // Recorded before booting for the same reason as a workspace generation.
        self.store.update(thread, |r| Record {
            verify_key: Some(verify_key),
            system_principal: Some(principal),
            sandbox_id: Some(sandbox.to_owned()),
            generation: Some(generation),
            binding_id: Some(binding.binding_id.clone()),
            ..r
        })?;
        self.boot(thread, &binding, &activation).await?;
        self.start_relay(thread, &binding.binding_id, generation)?;
        boot::healthy(&self.http, record.port, 240).await?;
        self.publish_route(thread)?;
        self.api(json!({"action": "ready", "threadId": thread, "generation": generation}))
            .await?;
        self.store.record(
            json!({"event": "ready", "threadId": thread, "sandboxName": record.name,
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
        let stopped = self
            .placement
            .stop(&self.authority(thread)?, &record.name, &sandbox)
            .await?;
        let receipt = self
            .api(
                json!({"action": "stopped", "threadId": thread, "generation": generation,
                "sandboxId": sandbox}),
            )
            .await?;
        self.store.record(
            json!({"event": "stopped", "threadId": thread, "sandboxId": sandbox,
            "generation": generation, "phase": format!("{:?}", stopped.phase),
            "draftCheckpoint": receipt["draftCheckpoint"]}),
        );
        Ok(())
    }

    /// A finished thread's environment is deleted once System has its work.
    async fn retire(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        if let Some(record) = self.store.records.get(thread).cloned() {
            self.unforward(thread).await;
            if let (Some(sandbox), Some(authority)) = (&record.sandbox_id, &record.authority) {
                self.placement
                    .delete(authority, &record.name, sandbox)
                    .await?;
            }
            self.store.remove(thread)?;
            self.store
                .record(json!({"event": "retired", "threadId": thread,
                "sandboxName": record.name, "sandboxId": record.sandbox_id}));
        }
        self.api(json!({"action": "retired", "threadId": thread,
            "sandboxId": work["sandboxId"]}))
            .await
            .map(|_| ())
    }

    async fn boot(&mut self, key: &str, binding: &boot::Binding, activation: &Value) -> Result<()> {
        let record = self.store.get(key)?.clone();
        let authority = self.authority(key)?;
        let (name, id) = (
            record.name.as_str(),
            record.sandbox_id.as_deref().unwrap_or(binding.sandbox_id()),
        );
        // A sandbox without the member's Codex sign-in receives it once: on a fresh
        // sandbox, or on a later boot after the member connected it.
        let codex = match (binding.thread_id(), &record.member_id) {
            (Some(_), Some(member)) => boot::codex_sign_in(&self.config.root, member, activation)?
                .filter(|_| record.binding_id.is_none() || record.codex_sign_in != Some(true)),
            _ => None,
        };
        let files = boot::prepare(&self.config, binding, activation, codex.as_deref())?;
        // The ready marker is uploaded last; the entry consumes this boot once.
        let (ready, rest) = files.names().split_last().context("boot files")?;
        for file in rest {
            let remote = format!("/sandbox/.system-minion/boot/{file}");
            self.placement
                .upload(&authority, name, id, &files.path(file), &remote)
                .await?;
        }
        // A thread minion starts with the published knowledge tree at its delegation's bound
        // revision (ADR 0008).
        if let Some(thread) = binding.thread_id() {
            let bundle = self
                .api(json!({"action": "thread_knowledge", "threadId": thread}))
                .await?;
            if boot::write_knowledge(&files, &bundle)? {
                self.placement
                    .upload_tree(
                        &authority,
                        name,
                        id,
                        &files.path("knowledge"),
                        "/sandbox/.system-minion/boot/knowledge",
                    )
                    .await?;
            }
        }
        self.placement
            .upload(
                &authority,
                name,
                id,
                &files.path(ready),
                &format!("/sandbox/.system-minion/boot/{ready}"),
            )
            .await?;
        if codex.is_some() {
            self.store.update(key, |r| Record {
                codex_sign_in: Some(true),
                ..r
            })?;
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
        self.create_workspace(work, prior, generation).await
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
        let authority = self.authority(&key)?;
        // A sandbox that is already gone counts as stopped; waking replaces it.
        let phase = match self
            .placement
            .stop(&authority, &record.name, &sandbox)
            .await
        {
            Ok(stopped) => format!("{:?}", stopped.phase),
            Err(_)
                if self
                    .placement
                    .sandbox(&authority, &record.name)
                    .await?
                    .is_none() =>
            {
                "missing".into()
            }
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
            return self.create_workspace(work, prior, generation).await;
        }
        self.store
            .record(json!({"event": "workspace_woke", "projectId": project,
            "sandboxId": sandbox, "generation": generation}));
        self.boot_workspace(project, &sandbox, generation).await
    }

    async fn wake_workspace_in_place(&mut self, key: &str, sandbox: &str) -> Result<()> {
        let record = self.store.get(key)?.clone();
        self.placement
            .start(&self.authority(key)?, &record.name, sandbox)
            .await
    }

    async fn create_workspace(
        &mut self,
        work: &Value,
        prior: Option<Record>,
        generation: i64,
    ) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        let authority = workspace_authority(work)?;
        let policy = self.config.workspace_policy.clone();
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
                    model_provider: Some(self.model_provider().is_some()),
                    ..Record::default()
                }
            };
        let record = Record {
            authority: Some(authority.clone()),
            ..record
        };
        self.store.put(&key, record.clone())?;
        let providers: Vec<String> = self
            .model_provider()
            .into_iter()
            .chain(self.selected_model_providers(work))
            .collect();
        // ADR 0010: reconcile an uncertain launch before retrying. Only this owner's
        // journaled, unrecorded allocation is reconciled; any other name collision
        // still fails explicitly in `create`.
        let launched = if uncertain {
            let lookup = self
                .placement
                .sandbox(&authority, &record.name)
                .await
                .map_err(|error| format!("{error:#}"));
            match presence::classify(None, lookup.clone()) {
                Presence::Missing(_) => None,
                Presence::Unknown(error) => bail!("cannot reconcile the earlier launch: {error}"),
                // A launch that reached the terminal Error phase never serves: discard
                // it; the paced retry then places this allocation afresh.
                Presence::Failed(_) => {
                    let found = lookup
                        .map_err(anyhow::Error::msg)?
                        .context("failed sandbox vanished")?;
                    self.placement
                        .delete(&authority, &record.name, &found.id)
                        .await?;
                    self.store
                        .record(json!({"event": "failed_sandbox_deleted", "subject": key,
                        "sandboxName": record.name, "sandboxId": found.id}));
                    bail!("discarded the earlier launch in its terminal Error phase");
                }
                _ => {
                    let found = lookup
                        .map_err(anyhow::Error::msg)?
                        .context("reconciled sandbox vanished")?;
                    self.placement
                        .start(&authority, &record.name, &found.id)
                        .await?;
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
                self.placement
                    .create(
                        &authority,
                        &Create {
                            name: &record.name,
                            template: placement::WORKSPACE_TEMPLATE,
                            policy: &policy,
                            providers: &providers,
                            command: &[ENTRY, "/usr/local/bin/system-agent"],
                        },
                    )
                    .await?
            }
        };
        self.store.update(&key, |r| Record {
            sandbox_id: Some(sandbox.id.clone()),
            ..r
        })?;
        self.store
            .record(json!({"event": "workspace_created", "projectId": project,
            "sandboxName": record.name, "sandboxId": sandbox.id,
            "template": placement::WORKSPACE_TEMPLATE}));
        self.boot_workspace(project, &sandbox.id, generation)
            .await?;
        self.delete_replaced(&key).await;
        Ok(())
    }

    /// Replaced workspace environments are deleted once their successor serves.
    async fn delete_replaced(&mut self, key: &str) {
        let Ok(record) = self.store.get(key).cloned() else {
            return;
        };
        let mut kept = Vec::new();
        for value in record.replaced {
            let Ok(old) = serde_json::from_value::<Record>(value.clone()) else {
                kept.push(value);
                continue;
            };
            let authority = old.authority.clone().or(record.authority.clone());
            let deleted = match (&old.sandbox_id, authority) {
                (Some(id), Some(authority)) => {
                    self.placement.delete(&authority, &old.name, id).await
                }
                _ => Ok(()),
            };
            match deleted {
                Ok(()) => self
                    .store
                    .record(json!({"event": "workspace_replaced_deleted",
                    "sandboxName": old.name, "sandboxId": old.sandbox_id})),
                Err(error) => {
                    self.store
                        .record(json!({"event": "workspace_replaced_delete_pending",
                        "sandboxName": old.name,
                        "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                    kept.push(value);
                }
            }
        }
        let _ = self.store.update(key, |r| Record {
            replaced: kept,
            ..r
        });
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
                "routeUrl": route::url(&self.config.ingress_url, &record.name)}))
            .await?;
        let binding =
            boot::Binding::workspace(&activation, project, sandbox, &record.name, generation)?;
        let (verify_key, principal) = boot::verifier(&activation)?;
        // System now holds this generation as starting. Record it before booting so a
        // failed boot is reconciled, and reported lost, as this generation rather than
        // the superseded one System would reject as stale.
        let execution = boot::execution_sha256(&self.config.root)?;
        self.store.update(&key, |r| Record {
            verify_key: Some(verify_key),
            system_principal: Some(principal),
            sandbox_id: Some(sandbox.to_owned()),
            generation: Some(generation),
            binding_id: Some(binding.binding_id.clone()),
            execution_sha256: Some(execution),
            ..r
        })?;
        self.boot(&key, &binding, &activation).await?;
        self.start_relay(&key, &binding.binding_id, generation)?;
        boot::healthy(&self.http, record.port, 240).await?;
        self.publish_route(&key)?;
        self.api(
            json!({"action": "workspace_ready", "projectId": project, "generation": generation}),
        )
        .await?;
        self.store
            .record(json!({"event": "workspace_ready", "projectId": project,
            "sandboxName": record.name, "sandboxId": sandbox, "generation": generation,
            "bindingId": binding.binding_id, "seconds": started.elapsed().as_secs_f64()}));
        Ok(())
    }

    /// Restarted owner: reopen tunnels and routes for generations still serving,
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

    /// Re-asks the provider about each unverified record once its backoff elapses.
    async fn reverify(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self
            .unverified
            .iter()
            .filter(|key| self.presence_backoff.ready(key, now))
            .cloned()
            .collect();
        for key in due {
            if self.reconcile(&key, "retry").await {
                self.unverified.remove(&key);
                self.presence_backoff.succeeded(&key);
            } else {
                self.presence_backoff.failed(&key, Instant::now());
            }
        }
    }

    /// Periodically asks the provider about every serving record so a sandbox
    /// that disappears or fails is recovered without an owner restart. Only
    /// loss and terminal failure are acted on here; serving records keep their
    /// tunnels untouched.
    async fn sweep(&mut self) {
        if self
            .swept_at
            .is_some_and(|at| at.elapsed() < SWEEP_INTERVAL)
        {
            return;
        }
        self.swept_at = Some(Instant::now());
        let keys: Vec<String> = self
            .store
            .records
            .iter()
            .filter(|(key, record)| record.generation.is_some() && !self.unverified.contains(*key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            let Some(record) = self.store.records.get(&key).cloned() else {
                continue;
            };
            if !needs_recovery(&self.presence(&record).await) {
                continue;
            }
            if !self.reconcile(&key, "sweep").await {
                self.unverified.insert(key.clone());
                self.presence_backoff.failed(&key, Instant::now());
            }
        }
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
            Presence::Failed(phase) => self.discard_failed(key, &record, generation, &phase).await,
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
                    let _ = self.publish_route(key);
                }
                if record.is_workspace()
                    && boot::execution_sha256(&self.config.root).is_ok_and(|current| {
                        boot::grant_changed(record.execution_sha256.as_deref(), &current)
                    })
                {
                    return self
                        .report_lost(
                            key,
                            &record,
                            generation,
                            "organization execution grant changed",
                        )
                        .await;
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

    /// A sandbox in the provider's terminal Error phase never serves again. It is
    /// deleted (idempotently) and its loss reported, so System requests the next
    /// generation through the normal replacement path.
    async fn discard_failed(
        &mut self,
        key: &str,
        record: &Record,
        generation: i64,
        phase: &str,
    ) -> bool {
        self.unforward(key).await;
        if let (Some(authority), Some(sandbox)) = (&record.authority, &record.sandbox_id) {
            if let Err(error) = self
                .placement
                .delete(authority, &record.name, sandbox)
                .await
            {
                self.store
                    .record(json!({"event": "failed_sandbox_delete_pending",
                    "subject": key, "generation": generation,
                    "error": format!("{error:#}").chars().take(200).collect::<String>()}));
                return false;
            }
            self.store
                .record(json!({"event": "failed_sandbox_deleted", "subject": key,
                "sandboxName": record.name, "sandboxId": sandbox, "generation": generation}));
        }
        let reason = format!("sandbox entered the provider's terminal {phase} phase");
        self.report_lost(key, record, generation, &reason).await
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

    /// Opens owner-local tunnels to the agent and relay ports of one environment.
    async fn forward(&mut self, key: &str) -> Result<()> {
        if let Some(tunnels) = self.tunnels.remove(key) {
            tunnels.iter().for_each(JoinHandle::abort);
        }
        let record = self.store.get(key)?.clone();
        let authority = self.authority(key)?;
        let id = record.sandbox_id.clone().context("no recorded sandbox")?;
        let relay_port = record.relay_port.unwrap_or_else(|| self.free_port(19000));
        let agent = tunnel::open(
            self.placement.clone(),
            authority.clone(),
            record.name.clone(),
            id.clone(),
            AGENT_PORT,
            record.port,
        )
        .await?;
        let relay = match tunnel::open(
            self.placement.clone(),
            authority,
            record.name.clone(),
            id,
            crate::system_relay::PORT,
            relay_port,
        )
        .await
        {
            Ok(relay) => relay,
            Err(error) => {
                agent.abort();
                return Err(error);
            }
        };
        self.tunnels.insert(key.to_owned(), [agent, relay]);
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
        if let Some(tunnels) = self.tunnels.remove(key) {
            tunnels.iter().for_each(JoinHandle::abort);
        }
        if let Some(record) = self.store.records.get(key) {
            self.routes.remove(&record.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sweep_recovers_only_loss_and_terminal_failure() {
        assert!(needs_recovery(&Presence::Missing("gone")));
        assert!(needs_recovery(&Presence::Failed("Failed".into())));
        for serving in [
            Presence::Ready,
            Presence::Stopped,
            Presence::Starting("Provisioning".into()),
            Presence::Unknown("transport".into()),
        ] {
            assert!(!needs_recovery(&serving), "{serving:?}");
        }
    }
}
