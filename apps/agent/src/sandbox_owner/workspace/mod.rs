//! What only Chief's shared team workspace does: provisioning, waking, stopping and
//! replacing it, its start status, its image revision (`image`) and quiet-time agent
//! upgrades. A workspace is persistent and never moves to Docker; delivery sandboxes
//! are in `super::delivery`.
pub(super) mod image;
pub(super) mod lifecycle;
pub(super) mod ready_watch;

use super::*;

/// Workspace agent ports count up from this far above the first port.
pub(super) const WORKSPACE_PORT_OFFSET: u16 = 40;

/// How long a team workspace must be quiet, to Studio or in its own relayed calls,
/// before the owner moves it to a newly installed agent (see
/// `Owner::upgrade_quiet_workspace`). A Chief turn
/// refreshes activity with each callback; this outlasts a long model step between them.
pub(super) const AGENT_UPGRADE_QUIET: Duration = Duration::from_secs(300);

/// How long a team workspace has been quiet, for moving it to a newly installed agent
/// or workspace image: the longer of Studio's quiet clock and the time since its agent
/// last called through this owner. Studio's clock also counts people reading
/// conversations in Studio, so a team that keeps Chief open never looks quiet to Studio
/// alone; the agent's own calls show whether a Chief turn runs. None of either while a
/// relayed call is in progress counts as busy for the agent's part.
pub(super) fn workspace_quiet(studio_quiet: Option<i64>, agent_quiet: Option<u64>) -> Option<i64> {
    let agent_quiet = agent_quiet.map(|quiet| i64::try_from(quiet).unwrap_or(i64::MAX));
    match (studio_quiet, agent_quiet) {
        (Some(studio), Some(agent)) => Some(studio.max(agent)),
        (studio, agent) => studio.or(agent),
    }
}

/// The longest a serving team workspace stays on an agent that is no longer the
/// installed one when it is never quiet: the limit a workspace behind the installed
/// image has (`workspace_image.rs`), so one clock bounds how far a workspace in constant
/// use lags a release. Ending it then interrupts the turn in progress.
pub(super) const AGENT_UPGRADE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// A team workspace belongs to its project; System itself places it.
pub(super) fn workspace_authority(
    work: &Value,
    runtime: crate::openshell::runtime::Runtime,
) -> Result<Authority> {
    Ok(Authority {
        runtime,
        actor: SYSTEM_PLACEMENT_ACTOR.to_owned(),
        organization: text(work, "organizationId")?.to_owned(),
        conversation: text(work, "projectId")?.to_owned(),
        size: Default::default(),
    })
}

impl Owner {
    pub(super) fn workspace_start_fence(
        &self,
        project: &str,
        phase: &Value,
        generation: &Value,
    ) -> (Value, Value) {
        self.workspace_start_status
            .get(project)
            .filter(|pending| pending["generation"].as_i64() > generation.as_i64())
            .map(|pending| (pending["phase"].clone(), pending["generation"].clone()))
            .unwrap_or_else(|| (phase.clone(), generation.clone()))
    }

    pub(super) fn queue_workspace_start_failure(
        &mut self,
        project: &str,
        phase: &Value,
        generation: &Value,
        class: &str,
        retry_at: Option<String>,
    ) {
        let (phase, generation) = self.workspace_start_fence(project, phase, generation);
        self.workspace_start_status.insert(
            project.to_owned(),
            json!({
                "action":"workspace_start_status", "projectId":project,
                "generation":generation, "phase":phase, "status":"failed",
                "failureClass":class, "nextAttemptAt":retry_at,
            }),
        );
    }

    pub(super) async fn publish_workspace_start_status(&mut self, env: &Value) {
        let Some(project) = env["projectId"].as_str() else {
            return;
        };
        let Some(mut body) = self.workspace_start_status.get(project).cloned() else {
            return;
        };
        // A readiness loss fences the boot before this poll observes it.
        if body["phase"] == "starting"
            && env["phase"] == "lost"
            && body["generation"] == env["generation"]
        {
            body["phase"] = env["phase"].clone();
            self.workspace_start_status
                .insert(project.to_owned(), body.clone());
        }
        // Activation can advance the generation during the current convergence.
        // Wait for the next desired-state observation before publishing its fence.
        if body["generation"].as_i64() > env["generation"].as_i64() {
            return;
        }
        if body["generation"] != env["generation"]
            || body["phase"] != env["phase"]
            || env["want"] != "run"
        {
            self.workspace_start_status.remove(project);
            return;
        }
        match self.api(body).await {
            Ok(_) => {
                self.workspace_start_status.remove(project);
            }
            Err(error) => self
                .store
                .record(json!({"event":"workspace_start_status_pending",
                "projectId":project, "error":format!("{error:#}")})),
        }
    }

    /// One team knowledge workspace per project, serving Chief sessions (ADR 0006).
    pub(super) async fn provision_workspace(&mut self, work: &Value) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        if let Some(record) = self
            .store
            .records
            .get(&key)
            .filter(|record| record.promotion.is_some())
            .cloned()
        {
            // An image update whose copy keeps failing must not take the workspace
            // down: it is given up and the current sandbox serves on its image below.
            match self.image_update_exhausted(&record) {
                Some(cause) if !self.promotions.contains_key(&key) => {
                    self.give_up_image_update(&key, &record, &cause).await?;
                    self.replace_unready_source(&key, &record);
                }
                _ => {
                    // A move that cannot go on would park the workspace with no
                    // sandbox serving: an image update gives up and restarts in place.
                    let error = match self.promote(work).await {
                        Err(error)
                            if error.downcast_ref::<backoff::Exhausted>().is_some()
                                && !self.promotions.contains_key(&key) =>
                        {
                            error
                        }
                        other => return other,
                    };
                    let Some(record) = self
                        .store
                        .records
                        .get(&key)
                        .filter(|record| {
                            record
                                .promotion
                                .as_ref()
                                .is_some_and(|intent| intent.workspace_image_revision.is_some())
                        })
                        .cloned()
                    else {
                        return Err(error);
                    };
                    self.give_up_image_update(&key, &record, &format!("{error:#}"))
                        .await?;
                }
            }
        }
        let generation = work["generation"].as_i64().context("generation")? + 1;
        // A workspace that starts a generation behind the installed image is replaced
        // at this start (`workspace_image.rs`).
        let behind = self.workspace_image_behind(&key);
        let prior = self.store.records.get(&key).cloned();
        let mut allow_wake = true;
        let mut running = false;
        if let Some(record) = prior.as_ref().filter(|record| record.sandbox_id.is_some()) {
            let presence = if record.pending_deletion.is_some() {
                Presence::Deleting
            } else {
                let lookup = self
                    .placement
                    .sandbox(&self.authority(&key)?, &record.name)
                    .await?;
                presence::classify(record.sandbox_id.as_deref(), Ok(lookup))
            };
            running = matches!(presence, Presence::Ready);
            match presence {
                Presence::Unschedulable => {
                    return Err(backoff::no_capacity("OpenShell placement returned"));
                }
                Presence::Deleting => {
                    let id = record
                        .sandbox_id
                        .as_deref()
                        .context("deleting sandbox identity missing")?;
                    self.delete_before_reallocation(&key, &self.authority(&key)?, &record.name, id)
                        .await?;
                    return self.create_workspace(work, prior, generation).await;
                }
                Presence::Unknown(error) => bail!("provider presence unknown: {error}"),
                Presence::Missing(_) => allow_wake = false,
                _ => {}
            }
        }
        // A sandbox this owner created and never booted (its record has no
        // generation) still waits for its first boot, for example after it waited
        // for a node. Boot it as it is: a reboot would spend a stop and a start,
        // more than a minute, on a sandbox that has run nothing.
        if running
            && !behind
            && let Some(record) = prior.as_ref().filter(|r| r.generation.is_none())
            && let Some(sandbox) = record.sandbox_id.clone()
        {
            let project = text(work, "projectId")?.to_owned();
            return self.boot_workspace(&project, &sandbox, generation).await;
        }
        // A workspace behind its image is copied at this start only from a running
        // sandbox whose files fit one copy; otherwise it boots in place on its image,
        // so a copy that would fail never takes it down (Foundry, 1 Dec 2026).
        let replace_image = allow_wake
            && behind
            && running
            && match prior.as_ref() {
                Some(record) => self.image_copy_fits(&key, record).await,
                None => false,
            }
            && self.transcripts_copied_at_start(&key).await;
        if replace_image
            && let Some(revision) = self.config.workspace_image_revision.clone()
            && let Some(record) = prior.as_ref()
        {
            // The move's own request identity lets its names wrap within the bound.
            let identity = uuid::Uuid::new_v4().to_string();
            let target_name =
                cleanup::next_target_name(&record.name, generation, true, &[record.name.as_str()])?;
            let create = self.promotion_create_for(
                record,
                work,
                true,
                &target_name,
                record
                    .authority
                    .clone()
                    .context("source authority missing")?,
                Some(&identity),
            )?;
            self.store.update(&key, |r| Record {
                promotion: Some(state::Promotion {
                    target_name,
                    target_id: None,
                    generation,
                    requests: vec![],
                    workspace_image_revision: Some(revision),
                    create: Some(create),
                    size: None,
                    step_up: false,
                    admission_started: None,
                    refused_targets: Vec::new(),
                    identity: Some(identity),
                    refused_creates: 0,
                    unready_sources: 0,
                    trigger: None,
                    capacity_wait: None,
                }),
                ..r
            })?;
            return self.promote(work).await;
        }
        if allow_wake && !replace_image && prior.as_ref().is_some_and(|p| p.sandbox_id.is_some()) {
            // A lost agent in a surviving sandbox boots its next generation in
            // place, keeping its identity and drafts: a stopped sandbox starts, a
            // running one reboots so its entry consumes the next boot. Repeated
            // losses replace it; drafts restore from checkpoints.
            let mode = self.in_place(&key, running);
            let action = match mode {
                InPlace::Replace => None,
                InPlace::Reboot => Some(workspace::lifecycle::Action::Reboot),
                InPlace::Start => Some(workspace::lifecycle::Action::Start),
            };
            if let Some(action) = action {
                return self.begin_workspace_step(work, action);
            }
        }
        self.create_workspace(work, prior, generation).await
    }

    /// A source that did not start in `SOURCE_NOT_READY_LIMIT` move attempts in a row
    /// is not restarted in place again: its losses are counted as enough to replace it
    /// (`InPlace::Replace`), so this start creates a successor on the installed image
    /// that restores from its checkpoints (hosted p55f, 1 Dec 2026: the source stayed in
    /// Error after its provider's repair window expired).
    fn replace_unready_source(&mut self, key: &str, record: &Record) {
        let unready = record
            .promotion
            .as_ref()
            .is_some_and(|intent| intent.unready_sources >= image::SOURCE_NOT_READY_LIMIT);
        if let (true, Some(sandbox)) = (unready, record.sandbox_id.clone()) {
            self.counted_losses
                .insert(key.to_owned(), (sandbox, REPLACE_AFTER_LOSSES));
            self.store
                .record(json!({"event": "workspace_source_replaced",
                "subject": key, "sandboxName": record.name}));
        }
    }

    /// Whether a lost workspace's transcripts were copied into Studio before it is
    /// replaced for its image. What could not be copied is recorded, and the
    /// workspace boots in place instead: the replacement follows when it next serves
    /// quiet, after its transcripts are copied (`replace_workspace_image`).
    async fn transcripts_copied_at_start(&mut self, key: &str) -> bool {
        match self.copy_transcripts(key).await {
            Ok(()) => true,
            Err(error) => {
                let error = format!("{error:#}").chars().take(400).collect::<String>();
                tracing::warn!(
                    subject = key,
                    error,
                    "workspace boots in place: its transcripts were not copied before an image update"
                );
                self.store
                    .record(json!({"event": "workspace_transcripts_unsynced",
                    "subject": key, "error": error}));
                false
            }
        }
    }

    /// After an in-place start or reboot of a workspace failed: replace it only when
    /// the provider confirms its sandbox is gone or failed. A still-starting sandbox
    /// may have an admitted driver operation whose effects are not settled; retain
    /// its runtime state and reconcile that operation instead of replacing it.
    pub(super) async fn replaceable(&mut self, key: &str, error: anyhow::Error) -> Result<()> {
        if backoff::permanent(&error) || backoff::refused_by_caller(&error) {
            return Err(error);
        }
        let record = self.store.get(key)?.clone();
        let presence = self.presence(&record).await;
        self.store.record(
            json!({"event": "workspace_in_place_unavailable", "subject": key,
            "presence": format!("{presence:?}"),
            "error": format!("{error:#}").chars().take(200).collect::<String>()}),
        );
        match presence {
            Presence::Missing(_) | Presence::Failed(_) | Presence::Unschedulable => Ok(()),
            other => {
                Err(error.context(format!("in-place recovery unsettled ({other:?}); retrying")))
            }
        }
    }

    /// Stop an idle workspace (ADR 0007). Each Chief conversation's draft tree is
    /// already durable in System, so compute can stop without a sandbox handshake.
    pub(super) async fn stop_workspace(&mut self, work: &Value) -> Result<()> {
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
        self.begin_workspace_step(work, workspace::lifecycle::Action::Stop)
    }

    /// Wake a stopped workspace in place on a recorded request: same sandbox and
    /// files, next generation, fresh binding key.
    pub(super) async fn wake_workspace(&mut self, work: &Value) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        let record = self.store.get(&key)?.clone();
        let sandbox = record.sandbox_id.clone().context("no recorded sandbox")?;
        if work["sandboxId"].as_str() != Some(sandbox.as_str()) {
            bail!("System and owner workspace identities differ");
        }
        self.begin_workspace_step(work, workspace::lifecycle::Action::Wake)
    }

    /// [`workspace_quiet`] for the workspace `key` that Studio describes in `env`.
    pub(super) fn quiet(&self, key: &str, env: &Value) -> Option<i64> {
        workspace_quiet(
            env["quietSeconds"].as_i64(),
            self.activity
                .get(key)
                .and_then(|activity| activity.quiet_seconds()),
        )
    }

    /// A running team workspace moves to a newly installed agent once Studio has seen
    /// it quiet for [`AGENT_UPGRADE_QUIET`] (the signal idle stopping uses), or its agent
    /// has made no call through this owner for as long (`workspace_quiet`), so the
    /// upgrade interrupts no Chief turn, or after [`AGENT_UPGRADE_LIMIT`] behind when
    /// it is never quiet. Its generation ends uncounted; the in-place reboot that
    /// follows keeps its files, starts the installed agent and takes the current
    /// execution grant. Threads keep their agent until their next start: they are
    /// short and stop when settled. A generation with no recorded agent digest runs an
    /// image that carries its own agent, which only a new image replaces.
    /// True when the generation was ended.
    pub(super) async fn upgrade_quiet_workspace(
        &mut self,
        key: &str,
        env: &Value,
        generation: i64,
    ) -> bool {
        // A workspace behind the installed image gets the installed agent with its
        // replacement, which the owner starts for one workspace at a time.
        if self.workspace_image_behind(key) {
            return false;
        }
        let Some(record) = self.store.records.get(key).cloned() else {
            return false;
        };
        let installed = self
            .config
            .sandbox_agent
            .as_ref()
            .map(|agent| &agent.digest);
        if record.kind.as_deref() != Some("workspace")
            || env["phase"] != "active"
            || record.generation != Some(generation)
        {
            return false;
        }
        if record.agent_digest.is_none()
            || installed.is_none()
            || record.agent_digest.as_ref() == installed
        {
            // A generation on the installed agent starts no clock.
            if record.agent_behind_since.is_some() {
                let _ = self.store.update(key, |record| Record {
                    agent_behind_since: None,
                    ..record
                });
            }
            return false;
        }
        let now = workspace::image::now();
        let since = match record.agent_behind_since {
            Some(since) => since,
            None => {
                let _ = self.store.update(key, |record| Record {
                    agent_behind_since: Some(now),
                    ..record
                });
                now
            }
        };
        let behind = now.saturating_sub(since);
        let agent_quiet = self
            .activity
            .get(key)
            .and_then(|activity| activity.quiet_seconds());
        let quiet = self
            .quiet(key, env)
            .is_some_and(|quiet| quiet >= AGENT_UPGRADE_QUIET.as_secs() as i64);
        if !quiet && behind < AGENT_UPGRADE_LIMIT.as_secs() {
            return false;
        }
        self.store
            .record(json!({"event": "agent_upgrade", "subject": key,
            "generation": generation, "from": record.agent_digest, "to": installed,
            "quietSeconds": env["quietSeconds"], "agentQuietSeconds": agent_quiet,
            "behindSeconds": behind}));
        let reason = if quiet {
            "installed agent changed while the workspace was quiet"
        } else {
            "installed agent changed and the workspace was not quiet for 24 hours"
        };
        self.lose(key, &record, generation, reason, Loss::Uncounted)
            .await;
        true
    }

    pub(super) async fn create_workspace(
        &mut self,
        work: &Value,
        prior: Option<Record>,
        generation: i64,
    ) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        let authority = workspace_authority(work, self.config.runtime())?;
        let policy = self
            .config
            .placement_policy(authority.runtime, true)?
            .clone();
        // A failed or uncertain launch leaves the intended name and port in the
        // journal. Retry that allocation, reconciling a sandbox the launch created.
        let uncertain = prior
            .as_ref()
            .is_some_and(|record| record.sandbox_id.is_none());
        let record =
            if let Some(record) = prior.as_ref().filter(|record| record.sandbox_id.is_none()) {
                record.clone()
            } else {
                let replaced: Vec<Value> = match &prior {
                    Some(prior) => {
                        self.unforward(&key).await;
                        // A fresh create copies nothing: the predecessor is never
                        // deleted when its successor serves (`delete_replaced`).
                        let retired = serde_json::to_value(Record {
                            replaced: vec![],
                            ..prior.clone()
                        })?;
                        prior.replaced.iter().cloned().chain([retired]).collect()
                    }
                    None => vec![],
                };
                let name = match &prior {
                    // Each create has its own request identity, so a workspace that
                    // outlives the name bound wraps instead of running out.
                    Some(prior) => {
                        let names: Vec<&str> = replaced
                            .iter()
                            .filter_map(|old| old["name"].as_str())
                            .collect();
                        cleanup::next_target_name(&prior.name, generation, true, &names)?
                    }
                    None => format!("tw-{}", compact(project)),
                };
                Record {
                    name,
                    creation_request_id: Some(uuid::Uuid::new_v4().to_string()),
                    port: self.free_port(
                        self.config
                            .first_port
                            .checked_add(WORKSPACE_PORT_OFFSET)
                            .context("the first port leaves no room for workspace ports")?,
                    )?,
                    kind: Some("workspace".into()),
                    workspace_image_revision: self.config.workspace_image_revision.clone(),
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
        // The predecessor is already revoked and journaled. Preserve its disk,
        // but release its compute before asking the provider for another slot.
        if !self.stop_replaced_workspace_compute(&key).await? {
            return Ok(());
        }
        let providers: Vec<String> = self
            .installation_model_provider(work)
            .into_iter()
            .chain(self.selected_model_providers(work))
            .collect();
        // ADR 0010: reconcile an uncertain launch before retrying. Only this owner's
        // journaled, unrecorded allocation is reconciled; any other name collision
        // still fails explicitly in `create`.
        let launched = if uncertain {
            let lookup = self.placement.sandbox(&authority, &record.name).await?;
            match presence::classify(None, Ok(lookup.clone())) {
                Presence::Missing(_) => None,
                Presence::Unknown(error) => bail!("cannot reconcile the earlier launch: {error}"),
                Presence::Deleting | Presence::Failed(_) => {
                    let found = lookup.context("cleanup sandbox vanished")?;
                    self.store.update(&key, |r| Record {
                        sandbox_id: Some(found.id.clone()),
                        ..r
                    })?;
                    self.delete_before_reallocation(&key, &authority, &record.name, &found.id)
                        .await?;
                    return Err(backoff::Waiting {
                        delay: Duration::ZERO,
                        state: "earlier allocation deleted; retrying a fresh physical name",
                    }
                    .into());
                }
                _ => {
                    let found = lookup.context("reconciled sandbox vanished")?;
                    self.resume_launch(
                        &key,
                        &authority,
                        &record.name,
                        &found.id,
                        found.unschedulable,
                    )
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
                let command = promotion::command(
                    &record.name,
                    &agent_bundle::command(agent_bundle::Role::Workspace),
                )?;
                let command = command.iter().map(String::as_str).collect::<Vec<_>>();
                let created = self
                    .placement
                    .create(
                        &authority,
                        &Create {
                            request_id: Some(record.creation_request_id()?),
                            name: &record.name,
                            template: placement::WORKSPACE_TEMPLATE,
                            policy: &policy,
                            providers: &providers,
                            command: &command,
                        },
                    )
                    .await;
                self.renew_refused_creation(&key, created)?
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
        self.boot_workspace(project, &sandbox.id, generation).await
    }

    /// Replaced workspace environments whose files their successor holds (a committed
    /// copy) are deleted once that successor serves. A fresh create copies nothing.
    pub(super) async fn delete_replaced(&mut self, key: &str) {
        if self.config.retain_replaced_workspaces {
            // Retained disks are stopped through the paced background cleanup.
            return;
        }
        let Ok(record) = self.store.get(key).cloned() else {
            return;
        };
        let mut kept = Vec::new();
        for value in record.replaced {
            // Only a predecessor whose files its successor holds goes at once. Any
            // other keeps its disk, stopped, for the retention period (hosted
            // p2923bad, 1 Dec 2026: a fresh successor served and the owner deleted the
            // only copy of the workspace's files).
            if !cleanup::copied(&value) {
                kept.push(value);
                continue;
            }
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

    pub(super) async fn boot_workspace(
        &mut self,
        project: &str,
        sandbox: &str,
        generation: i64,
    ) -> Result<()> {
        let hold = self.drain.hold_boot();
        let key = workspace_key(project);
        let started = std::time::Instant::now();
        let record = self.store.get(&key)?.clone();
        self.forward(&key).await?;
        let grant = boot::Grant::read(&self.config.root);
        let revision = grant
            .as_ref()
            .ok()
            .and_then(|grant| grant.revision.as_deref());
        let activation = self
            .api(json!({"action": "workspace_activate", "projectId": project,
                "generation": generation, "sandboxId": sandbox, "sandboxName": record.name,
                "routeUrl": route::url(&self.config.ingress_url, &record.name),
                "applicationRevision": revision}))
            .await?;
        self.workspace_start_status.insert(
            project.to_owned(),
            json!({
                "action":"workspace_start_status", "projectId":project,
                "phase":"starting", "generation":generation, "status":"starting",
            }),
        );
        let binding =
            boot::Binding::workspace(&activation, project, sandbox, &record.name, generation)?;
        let (verify_key, principal) = boot::verifier(&activation)?;
        // System now holds this generation as starting. Record it before booting so a
        // failed boot is reconciled, and reported lost, as this generation rather than
        // the superseded one System would reject as stale.
        let grant = grant?;
        self.store.update(&key, |r| Record {
            verify_key: Some(verify_key),
            system_principal: Some(principal),
            sandbox_id: Some(sandbox.to_owned()),
            generation: Some(generation),
            binding_id: Some(binding.binding_id.clone()),
            execution_sha256: Some(grant.sha256.clone()),
            execution_scope_sha256: Some(grant.scope_sha256),
            execution_revision: grant.revision,
            ..r
        })?;
        let ready = Ready::Workspace {
            project: project.to_owned(),
            sandbox: sandbox.to_owned(),
            generation,
            binding: binding.binding_id.clone(),
            started,
        };
        self.boot_and_await(&key, binding, activation, ready, Instant::now(), hold)
            .await
    }
}

#[cfg(test)]
mod upgrade_quiet_tests {
    use super::workspace_quiet;

    /// On Foundry a team that kept Chief open in Studio held Studio's quiet clock under
    /// a minute for 18 hours while its agent sat idle for hours at a time.
    #[test]
    fn an_idle_agent_is_quiet_even_while_people_read_its_conversations() {
        assert_eq!(workspace_quiet(Some(5), Some(400)), Some(400));
        assert_eq!(workspace_quiet(Some(400), Some(5)), Some(400));
        // A relayed call in progress leaves Studio's clock to decide, as before.
        assert_eq!(workspace_quiet(Some(5), None), Some(5));
        assert_eq!(workspace_quiet(None, Some(30)), Some(30));
        assert_eq!(workspace_quiet(None, None), None);
    }
}
