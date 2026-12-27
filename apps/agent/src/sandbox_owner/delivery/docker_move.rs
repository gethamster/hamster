//! A delivery sandbox's moves to Docker and its step up a size after running out of
//! memory. Both go through the shared transfer engine (`super::super::promotion`); a
//! team workspace never moves to Docker.
use crate::openshell::runtime::Runtime;
use crate::sandbox_owner::delivery::size::Size;
use crate::sandbox_owner::promotion::*;
use crate::sandbox_owner::state::Promotion;
use crate::sandbox_owner::*;
use anyhow::ensure;

/// Refusals in a row by the sandbox's own helper after which a move to Docker goes
/// through a replacement instead of a copy (`Owner::move_by_replacement`).
pub(in crate::sandbox_owner) const MOVE_REFUSALS: u32 = 3;

/// Targets a thread's move to Docker may fail to copy into before it goes through a
/// replacement instead (`Owner::move_exhausted`); other moves park.
pub(in crate::sandbox_owner) const MOVE_COPY_FAILURES: usize = 3;

/// How long a thread's move may wait for a target to start before it ends
/// (`Owner::end_waiting_move`), over all the targets it tried. A new machine takes about a
/// minute, so a move that waits this long asks for one the cluster cannot add, such as a
/// size no machine has.
pub(in crate::sandbox_owner) const MOVE_WAIT: Duration = Duration::from_secs(60 * 60);

/// How long the owner does not try a kind of move again after `MOVE_WAIT` ended it. What
/// asked for it is still there (a Docker request stays in the sandbox), so without this the
/// next look would start the same move, and the thread cannot work while one waits.
pub(in crate::sandbox_owner) const MOVE_HOLD: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether a kind of move of this thread is not tried now (`MOVE_HOLD`).
fn move_held(record: &Record, step_up: bool) -> bool {
    let now = workspace::image::now();
    record
        .move_holds
        .iter()
        .any(|hold| hold.step_up == step_up && now.saturating_sub(hold.since) < MOVE_HOLD.as_secs())
}

impl Owner {
    /// The size a thread sandbox steps up to after running out of memory, when its
    /// runtime steps up and it is below its project's largest size, among the sizes this
    /// host offers. Team workspaces do not step up.
    pub(in crate::sandbox_owner) fn step_up_size(
        &self,
        key: &str,
        authority: &Authority,
    ) -> Option<Size> {
        if key.starts_with("workspace:")
            || !self.config.step_up_runtimes.contains(&authority.runtime)
        {
            return None;
        }
        authority
            .size
            .step_up_to(self.delivery_for(key).largest_size)
            .filter(|size| self.config.thread_sizes.contains(size))
    }

    /// The size a move to Docker keeps: the source's, where Docker sandboxes step up
    /// too and the host still declares it; otherwise the Standard base, which on a
    /// standalone host is the whole operator VM profile.
    pub(in crate::sandbox_owner) fn docker_size(&self, source: &Authority) -> Size {
        self.placed_size(Runtime::Docker, source.size)
    }

    /// A capability signal is a request, never permission to change policy or identity.
    /// An out-of-memory kill moves a thread sandbox up one size the same way.
    /// True when this pass is done: a move was requested or the environment lost.
    pub(in crate::sandbox_owner) async fn poll_docker(
        &mut self,
        key: &str,
        work: &serde_json::Value,
    ) -> Result<bool> {
        let record = self.store.get(key)?.clone();
        let authority = record
            .authority
            .as_ref()
            .context("placement authority missing")?;
        let step_up = self
            .step_up_size(key, authority)
            .filter(|_| !move_held(&record, true));
        let stepping_up = record
            .promotion
            .as_ref()
            .is_some_and(|intent| intent.step_up);
        if authority.runtime != Runtime::Standard && step_up.is_none() && !stepping_up {
            return Ok(false);
        }
        if record.promotion.is_none() {
            let id = record
                .sandbox_id
                .as_deref()
                .context("placement identity missing")?;
            // A failed poll must not stop the presence check that follows: a gone,
            // failed or unreachable sandbox is found there and recovered.
            // A project with Docker off never moves to Docker: its docker command says so.
            // Chief's workspace has Docker off too, but is still polled: the poll is how
            // the owner notices its commands failing (`exec_failed`).
            let workspace = key.starts_with("workspace:");
            let docker_off =
                self.delivery_for(key).docker == super::delivery::size::DockerMode::Off;
            let requests = if authority.runtime == Runtime::Standard && (!docker_off || workspace) {
                match self
                    .placement
                    .docker_requests(authority, &record.name, id)
                    .await
                {
                    Ok(requests) => {
                        self.exec_failing_since.remove(key);
                        // A request left from before Docker was off there moves nothing,
                        // nor does one no machine was free for.
                        if docker_off || move_held(&record, false) {
                            Vec::new()
                        } else {
                            requests
                        }
                    }
                    Err(error) => {
                        let generation =
                            work["generation"].as_i64().context("generation missing")?;
                        return Ok(self.exec_failed(key, &record, generation, &error).await);
                    }
                }
            } else {
                Vec::new()
            };
            // What asked for Docker, for the thread to show with the move.
            let trigger = match requests.first() {
                Some(request) => {
                    self.placement
                        .docker_trigger(authority, &record.name, id, request)
                        .await
                }
                None => None,
            };
            let (size, step_up) = if !requests.is_empty() {
                (self.docker_size(authority), false)
            } else if let Some(size) = step_up
                && self.ran_out_of_memory(key, &record, authority, id).await
            {
                (size, true)
            } else {
                return Ok(false);
            };
            let generation = work["generation"].as_i64().context("generation missing")? + 1;
            let target_name = if let Some(project) = key.strip_prefix("workspace:") {
                format!("tw-{}-{generation}", compact(project))
            } else {
                format!("tm-{}-{generation}", compact(key))
            };
            if !matches!(self.presence(&record).await, Presence::Ready) {
                return Ok(false);
            }
            if let Err(error) = self.preflight_workspace(&record).await {
                self.store
                    .record(json!({"event":"workspace_transfer_preflight_failed",
                    "subject":key,"error":format!("{error:#}")}));
                if !step_up && self.move_refused(key, &error) {
                    return self
                        .move_by_replacement(key, work, &error, trigger.as_deref())
                        .await;
                }
                return Ok(false);
            }
            self.move_refusals.remove(key);
            let intent = Promotion {
                target_name,
                target_id: None,
                generation,
                requests,
                workspace_image_revision: None,
                create: None,
                size: Some(size),
                step_up,
                admission_started: Some(false),
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: trigger.filter(|_| !step_up),
                capacity_wait: None,
            };
            let create = self.promotion_create_for(
                &record,
                work,
                key.starts_with("workspace:"),
                &intent.target_name,
                intent.target(authority),
                None,
            )?;
            self.store.update(key, |r| Record {
                promotion: Some(Promotion {
                    create: Some(create),
                    ..intent
                }),
                ..r
            })?;
        }
        // A failed save can leave the intent only in memory. Checkpoint before fencing.
        self.store.update(key, |record| record)?;
        if record.promotion.is_some() {
            if !matches!(self.presence(self.store.get(key)?).await, Presence::Ready) {
                return Ok(false);
            }
            if let Err(error) = self.preflight_workspace(self.store.get(key)?).await {
                self.store
                    .record(json!({"event":"workspace_transfer_preflight_failed",
                    "subject":key,"error":format!("{error:#}")}));
                let saved = self.store.get(key)?.clone();
                if self.move_by_replacement_allowed(key, &saved) && self.move_refused(key, &error) {
                    self.give_up_move(key, &saved, &format!("{error:#}"))
                        .await?;
                    let trigger = saved
                        .promotion
                        .as_ref()
                        .and_then(|intent| intent.trigger.clone());
                    return self
                        .move_by_replacement(key, work, &error, trigger.as_deref())
                        .await;
                }
                return Ok(false);
            }
        }
        let intent = self
            .store
            .get(key)?
            .promotion
            .clone()
            .context("move intent missing")?;
        self.unforward(key).await;
        // Studio fences the old binding before authorizing the next generation.
        let body = match key.strip_prefix("workspace:") {
            Some(project) => {
                json!({"action":"workspace_lost","projectId":project,"generation":work["generation"],"reason":"Docker capability requested; interrupted commands must not be replayed automatically"})
            }
            None if intent.step_up => {
                let to = intent.target(authority).size;
                json!({"action":"lost","threadId":key,"generation":work["generation"],
                    "reason":format!("The sandbox ran out of memory and moves up to {} if a machine for it is free; interrupted commands must not be replayed automatically", to.label()),
                    "stepUp":{"from":authority.size,"to":to,"because":"out_of_memory"}})
            }
            // A planned move, not a loss: Studio neither counts nor shows it as one.
            None => {
                let mut body = json!({"action":"lost","threadId":key,"generation":work["generation"],"move":"docker","reason":"Docker capability requested; interrupted commands must not be replayed automatically"});
                if let Some(trigger) = &intent.trigger {
                    body["trigger"] = json!(trigger);
                }
                body
            }
        };
        self.api(body).await?;
        if intent.step_up {
            self.store.record(json!({"event":"size_step_up_requested","subject":key,
                "from":authority.size,"to":intent.target(authority).size,"because":"out_of_memory"}));
        } else {
            self.store.record(
                json!({"event":"docker_promotion_requested","subject":key,"runtime":"docker"}),
            );
        }
        Ok(true)
    }

    /// Counts a failed preflight of a thread's move to Docker. Only the sandbox's own
    /// helper refusing the export counts (`HelperRefused`); a transport failure neither
    /// counts nor clears the count. True at the third refusal in a row.
    pub(in crate::sandbox_owner) fn move_refused(
        &mut self,
        key: &str,
        error: &anyhow::Error,
    ) -> bool {
        if key.starts_with("workspace:") {
            return false;
        }
        if error
            .downcast_ref::<super::placement::HelperRefused>()
            .is_none()
        {
            return false;
        }
        let refusals = self.move_refusals.entry(key.to_owned()).or_insert(0);
        *refusals += 1;
        *refusals >= MOVE_REFUSALS
    }

    /// The sandbox's own helper keeps refusing to copy its workspace, as an image older
    /// than a helper fix does after a restart in place keeps that image. Asking again
    /// cannot succeed, so the thread's sandbox is ended as a move to Docker (`"move"`, never
    /// counted as a loss) and replaced on Docker
    /// (`Record::docker_wanted`, `Owner::replacement_authority`); its code continues from
    /// the last code checkpoint, as after any loss.
    pub(in crate::sandbox_owner) async fn move_by_replacement(
        &mut self,
        key: &str,
        work: &Value,
        error: &anyhow::Error,
        trigger: Option<&str>,
    ) -> Result<bool> {
        self.move_refusals.remove(key);
        self.store.update(key, |record| Record {
            docker_wanted: true,
            ..record
        })?;
        self.unforward(key).await;
        let cause = format!("{error:#}");
        let cause = cause.trim().chars().take(160).collect::<String>();
        // A planned move, not a loss: Studio neither counts nor shows it as one.
        let mut body = json!({"action":"lost","threadId":key,"generation":work["generation"],
            "move":"docker","reason":replacement_reason(&cause)});
        if let Some(trigger) = trigger {
            body["trigger"] = json!(trigger);
        }
        self.api(body).await?;
        self.store
            .record(json!({"event":"docker_move_by_replacement","subject":key,
            "runtime":"docker","error":cause}));
        Ok(true)
    }

    /// Whether a stuck move of this environment can go through a replacement on Docker:
    /// only a thread's move to Docker. A team workspace has no code checkpoint, and a
    /// step-up or an image refresh is not a move to Docker.
    pub(in crate::sandbox_owner) fn move_by_replacement_allowed(
        &self,
        key: &str,
        record: &Record,
    ) -> bool {
        !key.starts_with("workspace:")
            && record
                .promotion
                .as_ref()
                .is_some_and(|intent| intent.workspace_image_revision.is_none() && !intent.step_up)
    }

    /// Why a thread's planned move to Docker must stop copying, if it must: copies into
    /// `MOVE_COPY_FAILURES` targets failed (an archive over the copy tool's limit fails
    /// every time), or the next target would have no valid name.
    pub(in crate::sandbox_owner) fn move_exhausted(
        &self,
        key: &str,
        record: &Record,
    ) -> Option<String> {
        if !self.move_by_replacement_allowed(key, record) {
            return None;
        }
        let intent = record.promotion.as_ref()?;
        if intent.refused_targets.len() >= MOVE_COPY_FAILURES {
            return Some(format!(
                "the workspace copy failed into {} Docker-capable sandboxes",
                intent.refused_targets.len()
            ));
        }
        if intent.target_id.is_some()
            && super::cleanup::next_name(&intent.target_name, intent.generation).is_err()
        {
            return Some("the move ran out of sandbox names".into());
        }
        None
    }

    /// Ends a thread's move to Docker without its copy: deletes the planned target, if
    /// one was placed, and marks the thread so its replacement starts on Docker from the
    /// last code checkpoint (`Record::docker_wanted`).
    pub(in crate::sandbox_owner) async fn give_up_move(
        &mut self,
        key: &str,
        record: &Record,
        cause: &str,
    ) -> Result<()> {
        self.discard_move_target(key, record).await?;
        self.move_refusals.remove(key);
        self.store.update(key, |record| Record {
            promotion: None,
            docker_wanted: true,
            ..record
        })?;
        self.store
            .record(json!({"event":"docker_move_given_up","subject":key,
            "cause":cause.chars().take(200).collect::<String>()}));
        Ok(())
    }

    /// Whether a thread's move has waited `MOVE_WAIT` for a target to start and must end,
    /// however many targets waited in that time. One whose target runs by now goes on: its
    /// machine came.
    pub(in crate::sandbox_owner) async fn move_waited_out(&self, record: &Record) -> Result<bool> {
        let Some(intent) = &record.promotion else {
            return Ok(false);
        };
        let now = workspace::image::now();
        let over = intent
            .capacity_wait
            .as_ref()
            .is_some_and(|wait| now.saturating_sub(wait.since) >= MOVE_WAIT.as_secs());
        if !over {
            return Ok(false);
        }
        let authority = intent.target(
            record
                .authority
                .as_ref()
                .context("source authority missing")?,
        );
        let target = self
            .placement
            .sandbox(&authority, &intent.target_name)
            .await?;
        Ok(target.is_none_or(|target| target.phase != placement::Phase::Ready))
    }

    /// Ends a thread's move whose target no machine took: deletes that target and holds
    /// this kind of move (`MOVE_HOLD`). The source and its files stay, and recovery starts
    /// it again in place. Unlike `give_up_move`, which replaces a source that cannot copy
    /// itself, nothing here is said against the source.
    pub(in crate::sandbox_owner) async fn end_waiting_move(
        &mut self,
        key: &str,
        record: &Record,
    ) -> Result<()> {
        let intent = record.promotion.as_ref().context("move intent missing")?;
        self.discard_move_target(key, record).await?;
        let step_up = intent.step_up;
        let since = workspace::image::now();
        self.store.update(key, |record| Record {
            promotion: None,
            move_holds: record
                .move_holds
                .into_iter()
                .filter(|hold| hold.step_up != step_up)
                .chain([state::MoveHold { step_up, since }])
                .collect(),
            ..record
        })?;
        self.counted_losses.remove(key);
        self.start_waits.over(key);
        let to = intent
            .size
            .filter(|_| step_up)
            .map_or("Docker", Size::label);
        let (minutes, hours) = (MOVE_WAIT.as_secs() / 60, MOVE_HOLD.as_secs() / 3600);
        let message = format!(
            "thread {key}: its move to {to} ended, because no machine took the new sandbox ({}) for {minutes} minutes. The thread goes on in its old sandbox ({}) with its files. The move is not tried again for {hours} hours.",
            intent.target_name, record.name
        );
        tracing::error!(subject = key, "{message}");
        self.store.record(
            json!({"event": "move_ended_without_a_machine", "subject": key,
            "sandboxName": intent.target_name, "sandboxId": intent.target_id,
            "stepUp": step_up, "to": to}),
        );
        self.alerts
            .send("thread_move_without_a_machine", key, &message);
        Ok(())
    }

    /// Deletes the target a move planned, if one was placed, so the move can end
    /// without its copy. The source and the move's journal are left as they are.
    pub(in crate::sandbox_owner) async fn discard_move_target(
        &mut self,
        key: &str,
        record: &Record,
    ) -> Result<()> {
        if let Some(intent) = &record.promotion {
            if intent.target_id.is_some() {
                self.discard_thread_promotion(key, record).await?;
            } else {
                // A target planned after a failed copy may have been placed without its
                // identity being saved: delete what the provider holds under its name.
                let authority = intent.target(
                    record
                        .authority
                        .as_ref()
                        .context("source authority missing")?,
                );
                if let Some(found) = self
                    .placement
                    .sandbox(&authority, &intent.target_name)
                    .await?
                {
                    ensure!(
                        record.sandbox_id.as_deref() != Some(found.id.as_str()),
                        "promotion destination aliases its authoritative source"
                    );
                    self.delete_before_reallocation(
                        key,
                        &authority,
                        &intent.target_name,
                        &found.id,
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    /// Whether the memory limit killed a process in this sandbox. A failed read is
    /// logged and counts as no: the next pass reads again.
    pub(in crate::sandbox_owner) async fn ran_out_of_memory(
        &self,
        key: &str,
        record: &Record,
        authority: &Authority,
        id: &str,
    ) -> bool {
        match self.placement.oom_kills(authority, &record.name, id).await {
            Ok(kills) => kills > 0,
            Err(error) => {
                // Every pass reads again, so this is not journaled.
                tracing::debug!(subject = key, error = %format!("{error:#}"), "memory events unread");
                false
            }
        }
    }

    /// A stopped or retired thread keeps its authoritative source until the
    /// exact admitted destination has been removed through the normal journal.
    pub(in crate::sandbox_owner) async fn discard_thread_promotion(
        &mut self,
        key: &str,
        source: &Record,
    ) -> Result<()> {
        let Some(intent) = &source.promotion else {
            return Ok(());
        };
        // The thread ended before its move reached admission: nothing was allocated.
        if intent.target_id.is_none() && intent.admission_started == Some(false) {
            self.store.update(key, |record| Record {
                promotion: None,
                ..record
            })?;
            self.store
                .record(json!({"event":"move_dropped","subject":key,
                "reason":"the thread ended before its move started"}));
            return Ok(());
        }
        let id = intent.target_id.as_deref().context(
            "uncommitted promotion identity is unresolved; preserve the source and admission journal",
        )?;
        ensure!(
            intent.target_name != source.name && source.sandbox_id.as_deref() != Some(id),
            "promotion destination aliases its authoritative source"
        );
        let authority = intent.target(
            source
                .authority
                .as_ref()
                .context("source authority missing")?,
        );
        self.delete_before_reallocation(key, &authority, &intent.target_name, id)
            .await
    }
}
