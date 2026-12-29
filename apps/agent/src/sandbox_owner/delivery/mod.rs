//! What only a thread's delivery sandbox does: its creation, start, stop and retirement,
//! its size and step-up, the Docker gate and moves to Docker (`docker_move`), code
//! checkpoints, media, previews, preparation files and the wind-down before a stop.
//! Chief's team workspace never runs any of this (`super::workspace`).
pub(super) mod docker_move;
pub(super) mod preparation;
pub(super) mod size;
mod start_wait;
pub(super) mod stopping;
mod wind_down;

use super::*;

/// The providers a thread sandbox attaches: the installation model credential and
/// the organization's selected model providers (neither when a model broker serves
/// models), the member's coding subscription (ADR 0006: coding sessions bill the
/// member who started the thread, whatever serves the thread's own model calls),
/// and the source providers Studio authorizes for this thread.
pub(super) fn thread_providers(
    installation: Option<String>,
    selected: Vec<String>,
    member: Option<&str>,
    work: &Value,
) -> Vec<String> {
    installation
        .into_iter()
        .chain(member.map(str::to_owned))
        .chain(selected)
        // Studio and sandbox access bind these credentials to the thread's
        // retained repository selection.
        .chain(
            work["githubProviders"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|name| {
                    name.starts_with("github-user-")
                        || name.starts_with("github-repo-")
                        || name.strip_prefix("system-provider-").is_some_and(|id| {
                            id.len() == 32
                                && id.bytes().all(|byte| {
                                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
                                })
                        })
                })
                .map(str::to_owned),
        )
        .collect()
}

/// On the Docker (Kata) runtime the host broker adds GitHub credentials outside the
/// guest, and a Docker sandbox pushes and opens pull requests as the member: only
/// the member's GitHub App user token (`github-user-…`) attaches, never the
/// project's installation token (`github-repo-…`). Without a user token git's
/// credential helper has no GitHub credential and stops, so nothing falls back to
/// the installation's bot identity. Sandbox access refuses an installation token on
/// a Docker sandbox too. The normal runtime keeps both.
pub(super) fn docker_github_providers(
    runtime: crate::openshell::runtime::Runtime,
    providers: Vec<String>,
) -> Vec<String> {
    if runtime != crate::openshell::runtime::Runtime::Docker {
        return providers;
    }
    providers
        .into_iter()
        .filter(|name| !name.starts_with("github-repo-"))
        .collect()
}

/// The Studio authorization context for a thread's environment.
pub(super) fn thread_authority(
    work: &Value,
    runtime: crate::openshell::runtime::Runtime,
) -> Result<Authority> {
    Ok(Authority {
        runtime,
        actor: text(work, "actorId")?.to_owned(),
        organization: text(work, "organizationId")?.to_owned(),
        conversation: text(work, "conversationId")?.to_owned(),
        size: Default::default(),
    })
}

impl Owner {
    /// ADR 0010: a launch that failed or went unanswered leaves its journaled name
    /// without a sandbox ID, and the provider may still hold a sandbox under it
    /// (for example one that failed readiness). Recording that sandbox lets
    /// `recover` treat it like any recorded one: adopt it, restart it in place,
    /// or replace it, instead of re-creating a name that already exists.
    pub(super) async fn reconcile_thread_launch(&mut self, thread: &str) -> Result<()> {
        let Some(record) = self
            .store
            .records
            .get(thread)
            .filter(|record| record.sandbox_id.is_none())
            .cloned()
        else {
            return Ok(());
        };
        let lookup = self
            .placement
            .sandbox(&self.authority(thread)?, &record.name)
            .await
            .map_err(|error| format!("{error:#}"));
        let found = match presence::classify(None, lookup.clone()) {
            Presence::Missing(_) => return Ok(()),
            Presence::Unknown(error) => bail!("cannot reconcile the earlier launch: {error}"),
            _ => lookup
                .map_err(anyhow::Error::msg)?
                .context("reconciled sandbox vanished")?,
        };
        self.store.update(thread, |r| Record {
            sandbox_id: Some(found.id.clone()),
            ..r
        })?;
        // A new sandbox: no window of an earlier one bounds its wait.
        self.close_windows(thread);
        self.store.record(
            json!({"event": "thread_launch_reconciled", "threadId": thread,
            "sandboxName": record.name, "sandboxId": found.id,
            "phase": format!("{:?}", found.phase)}),
        );
        Ok(())
    }

    pub(super) async fn create_thread_sandbox(
        &mut self,
        thread: &str,
        record: &Record,
        work: &Value,
    ) -> Result<String> {
        let mut authority = record.authority.clone().context("thread authority")?;
        // A saved uncreated record can carry a size from another runtime or an earlier
        // host configuration (Foundry, Dec 2026: a Docker replacement inherited the
        // project's Large size from the Standard runtime). Clamp to the sizes this
        // runtime actually declares before placing so the sandbox wakes without manual
        // state edits.
        let size = self.placed_size(authority.runtime, authority.size);
        if authority.size != size {
            authority.size = size;
            self.store.update(thread, |mut r| {
                if let Some(saved) = r.authority.as_mut() {
                    saved.size = size;
                }
                r
            })?;
        }
        // Coding sessions bill the member who started the thread (ADR 0006).
        // Studio records whether the member saved a subscription; access and
        // Studio authorize attaching it to this actor's thread only.
        let member = format!("claude-sub-{}", compact(&authority.actor));
        let subscribed = work["claudeSubscription"].as_bool() == Some(true);
        let providers = self.environment_providers(work, false, &authority);
        // A sandbox that stepped up keeps its size when it is placed again.
        let template = authority.size.template(placement::THREAD_TEMPLATE);
        let command = promotion::command(
            &record.name,
            &agent_bundle::command(agent_bundle::Role::Thread),
        )?;
        let command = command.iter().map(String::as_str).collect::<Vec<_>>();
        let created = self
            .placement
            .create_with_start_image(
                &authority,
                &Create {
                    request_id: Some(record.creation_request_id()?),
                    name: &record.name,
                    template: &template,
                    policy: self.config.placement_policy(authority.runtime, false)?,
                    providers: &providers,
                    command: &command,
                },
            )
            .await;
        // The start image access reported, kept only for a created sandbox.
        let (created, report) = match created {
            Ok((sandbox, report)) => (Ok(sandbox), report),
            Err(error) => (Err(error), None),
        };
        let sandbox = self.renew_refused_creation(thread, created)?;
        self.capacity.available();
        self.store.update(thread, |r| Record {
            sandbox_id: Some(sandbox.id.clone()),
            claude_subscription: subscribed.then_some(member.clone()),
            start_image: report.map(|report| state::StartImage {
                sandbox_id: sandbox.id.clone(),
                report,
                promoted: false,
            }),
            ..r
        })?;
        self.store
            .record(json!({"event": "created", "threadId": thread,
            "sandboxName": record.name, "sandboxId": sandbox.id, "template": template,
            "claudeSubscription": subscribed.then_some(member)}));
        Ok(sandbox.id)
    }

    /// The size this host may place for `runtime`. A runtime whose sizes the operator
    /// did not declare (such as a standalone host's Kata Docker runtime, which already
    /// runs on the host's whole VM profile) always places the base `Standard` template;
    /// otherwise sandbox access refuses `<template>-<size>` as differing from the
    /// operator-pinned template and policy.
    pub(super) fn placed_size(
        &self,
        runtime: crate::openshell::runtime::Runtime,
        size: delivery::size::Size,
    ) -> delivery::size::Size {
        if self.config.step_up_runtimes.contains(&runtime)
            && self.config.thread_sizes.contains(&size)
        {
            size
        } else {
            delivery::size::Size::Standard
        }
    }

    /// Where a thread's new sandbox goes (Settings > Delivery): on the Docker runtime from
    /// the start when its project has Docker always on and this host has both runtimes,
    /// and at the project's default size on a runtime whose sizes the operator declared.
    pub(super) fn new_thread_authority(&self, env: &Value) -> Result<Authority> {
        use crate::openshell::runtime::Runtime;
        let delivery = delivery::size::Delivery::of(env);
        let runtime = if delivery.docker == delivery::size::DockerMode::Always
            && self.config.standard_policy.is_some()
        {
            Runtime::Docker
        } else {
            self.config.runtime()
        };
        let mut authority = thread_authority(env, runtime)?;
        authority.size = self.placed_size(runtime, delivery.size);
        Ok(authority)
    }

    /// The placement for a thread's next sandbox. A replacement keeps the Docker runtime
    /// and the size of the sandbox it replaces, or moves to Docker when that sandbox could
    /// not copy itself there (`Record::docker_wanted`), while this host offers them and the
    /// project has not turned Docker off. Otherwise work that needed Docker would start
    /// Standard again and have to ask and move once more.
    pub(super) fn replacement_authority(
        &self,
        env: &Value,
        prior: Option<&Record>,
    ) -> Result<Authority> {
        use crate::openshell::runtime::Runtime;
        let mut authority = self.new_thread_authority(env)?;
        let Some((prior, before)) =
            prior.and_then(|prior| prior.authority.as_ref().map(|before| (prior, before)))
        else {
            return Ok(authority);
        };
        let docker = delivery::size::Delivery::of(env).docker != delivery::size::DockerMode::Off
            && self.config.standard_policy.is_some()
            && (before.runtime == Runtime::Docker || prior.docker_wanted);
        if docker {
            authority.runtime = Runtime::Docker;
        }
        authority.size = self.placed_size(authority.runtime, authority.size);
        let size = if authority.runtime == before.runtime || docker {
            before.size
        } else {
            authority.size
        };
        let candidate = self.placed_size(authority.runtime, size);
        if candidate > authority.size {
            authority.size = candidate;
        }
        Ok(authority)
    }

    /// A start of the thread's existing sandbox failed. While the provider refuses it for
    /// less than the startup window, or fewer than three times, the error stands and the
    /// start is retried. After that, a sandbox the provider still reports stopped or failed
    /// never starts again (a Docker-capable sandbox past its 24-hour limit, Foundry,
    /// 29 Nov 2026): it is deleted and replaced. A start the gateway refused for a reason of
    /// its own, or that only waits (`thread_start_wait`), never counts.
    pub(super) async fn replace_unstartable(
        &mut self,
        thread: &str,
        authority: &Authority,
        prior: &Record,
        error: anyhow::Error,
    ) -> Result<()> {
        if backoff::refused_by_caller(&error) {
            return Err(error);
        }
        let presence = self.presence(prior).await;
        if let Some(wait) = self.thread_start_wait(thread, prior, &presence) {
            return Err(wait);
        }
        if presence != Presence::DiskLost
            && !self.start_keeps_failing(thread, Instant::now(), STARTUP_WINDOW)
        {
            return Err(error);
        }
        let sandbox = prior.sandbox_id.as_deref().context("no recorded sandbox")?;
        match presence {
            Presence::Stopped | Presence::Failed(_) | Presence::DiskLost => {}
            Presence::Missing(_) => {
                self.forget_refusals(thread);
                return Ok(());
            }
            _ => return Err(error),
        }
        self.store
            .record(json!({"event": "replacing_unstartable", "threadId": thread,
            "sandboxId": sandbox,
            "error": format!("{error:#}").chars().take(200).collect::<String>()}));
        self.forget_refusals(thread);
        if let Err(error) = self.placement.delete(authority, &prior.name, sandbox).await {
            // The replacement takes a new name; the leftover stays in `replaced`.
            self.store
                .record(json!({"event": "delete_blocked", "threadId": thread,
                "sandboxId": sandbox,
                "error": format!("{error:#}").chars().take(200).collect::<String>()}));
        }
        Ok(())
    }

    /// The thread's Settings > Delivery, as Studio last handed it over. Chief's team
    /// workspace is shared by every teammate and never runs Docker: Docker is off there,
    /// so its docker command says so and the owner never moves it to Docker.
    pub(super) fn delivery_for(&self, key: &str) -> delivery::size::Delivery {
        if key.starts_with("workspace:") {
            return delivery::size::Delivery {
                docker: delivery::size::DockerMode::Off,
                ..delivery::size::Delivery::default()
            };
        }
        self.delivery.get(key).copied().unwrap_or_default()
    }

    /// Whether a sandbox at `authority` can run Docker, as the thread shows it. On a host
    /// with both runtimes that is the Docker runtime; a host with only one lets the docker
    /// command run unless the project turned Docker off.
    pub(super) fn with_docker(&self, key: &str, authority: &Authority) -> bool {
        if self.config.standard_policy.is_some() {
            authority.runtime == crate::openshell::runtime::Runtime::Docker
        } else {
            self.delivery_for(key).docker != delivery::size::DockerMode::Off
        }
    }

    /// Tells the thread image's docker gate what `docker` does in this sandbox
    /// (`delivery::size::docker_gate`). An image without the gate ignores the file.
    pub(super) async fn place_docker_gate(
        &self,
        key: &str,
        authority: &Authority,
        name: &str,
        id: &str,
    ) -> Result<()> {
        let on_docker = authority.runtime == crate::openshell::runtime::Runtime::Docker;
        let gate = delivery::size::docker_gate(self.delivery_for(key).docker, on_docker);
        let script = r#"set -eu; umask 022; mkdir -p /sandbox/.system-minion; cat > /sandbox/.system-minion/docker.part; mv /sandbox/.system-minion/docker.part /sandbox/.system-minion/docker"#;
        self.placement
            .exec(
                authority,
                name,
                id,
                ["/bin/sh", "-c", script].map(str::to_owned).to_vec(),
                gate.as_bytes().to_vec(),
            )
            .await
    }

    pub(super) async fn start_thread(
        &mut self,
        thread: &str,
        sandbox: &str,
        generation: i64,
    ) -> Result<()> {
        if self.capacity.subject() == Some(thread) {
            self.capacity.available();
        }
        let hold = self.drain.hold_boot();
        let started = std::time::Instant::now();
        let record = self.store.get(thread)?.clone();
        self.forward(thread).await?;
        let mut activate = json!({"action": "activate", "threadId": thread, "generation": generation,
            "sandboxId": sandbox, "sandboxName": record.name,
            "routeUrl": route::url(&self.config.ingress_url, &record.name)});
        // Studio records the image this sandbox started from with the activation
        // that makes it the thread's sandbox; a later generation sends none.
        let start_image = record
            .start_image
            .as_ref()
            .filter(|start| start.sandbox_id == sandbox);
        if let Some(start) = start_image {
            activate["startImage"] = json!({"report": start.report, "promoted": start.promoted});
        }
        // Studio records the size and Docker state each sandbox allocation starts with.
        if let Some(authority) = &record.authority {
            activate["sandbox"] =
                json!({"size": authority.size, "docker": self.with_docker(thread, authority)});
        }
        // Studio tells the agent what became of its files. It compares sandboxes by name
        // only, and a sandbox a move copied has another name (`recovery::Files` there).
        activate["disk"] = disk_origin(&record);
        let activation = self.api(activate).await?;
        if record.start_image.is_some() || record.disk_unsure {
            self.store.update(thread, |r| Record {
                start_image: None,
                disk_unsure: false,
                ..r
            })?;
        }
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
        let ready = Ready::Thread {
            thread: thread.to_owned(),
            sandbox: sandbox.to_owned(),
            generation,
            binding: binding.binding_id.clone(),
            started,
        };
        self.boot_and_await(thread, binding, activation, ready, Instant::now(), hold)
            .await
    }

    pub(super) async fn stop_thread(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        let generation = work["generation"].as_i64().context("generation")?;
        let record = self.store.get(thread)?.clone();
        let sandbox = record.sandbox_id.clone().context("no recorded sandbox")?;
        let begin = if self.ending.contains_key(thread) {
            None
        } else {
            // An owner that stopped after acknowledging resumes at the stop.
            if work["phase"] == "quiesced" {
                self.api(
                    json!({"action": "acknowledge", "threadId": thread, "generation": generation}),
                )
                .await?;
            }
            let mut steps = step_timing::Steps::new("stop", thread);
            self.discard_thread_promotion(thread, &record).await?;
            self.unforward(thread).await;
            steps.mark("discard_promotion_and_unforward");
            Some(steps)
        };
        let paused = self.pause(thread, &record, &sandbox, begin).await?;
        let (mut steps, stopped) = (paused.steps, paused.result?);
        anyhow::ensure!(
            stopped.id == sandbox && stopped.phase == placement::Phase::Stopped,
            "thread sandbox stop is not confirmed"
        );
        let receipt = self
            .api(
                json!({"action": "stopped", "threadId": thread, "generation": generation,
                "sandboxId": sandbox}),
            )
            .await?;
        steps.mark("api_stopped_with_draft_checkpoint");
        self.store.record(
            json!({"event": "stopped", "threadId": thread, "sandboxId": sandbox,
            "generation": generation, "phase": format!("{:?}", stopped.phase),
            "draftCheckpoint": receipt["draftCheckpoint"]}),
        );
        Ok(())
    }

    /// A finished thread's environment is deleted once System has its work. Studio hears of it
    /// whatever it wants of the thread by then: it still names the deleted sandbox and counts
    /// its place. One that it wants again asks for a new sandbox with its next message. The
    /// record goes last, so that a report that failed is repeated.
    pub(super) async fn retire_thread(&mut self, work: &Value) -> Result<()> {
        let thread = text(work, "threadId")?;
        let record = self.store.records.get(thread).cloned();
        if let Some(record) = &record {
            if !self.ending.contains_key(thread) {
                // Its unfinished move was discarded before the deletion was written down.
                if !record.retires() {
                    self.discard_thread_promotion(thread, record).await?;
                }
                self.unforward(thread).await;
            }
            self.delete_sandboxes(thread, work["want"] == "run").await?;
        }
        // Without a sandbox Studio already waits for a new one: a report would withdraw that.
        if work["want"] == "retire" || !work["sandboxId"].is_null() {
            self.api(json!({"action": "retired", "threadId": thread,
                "sandboxId": work["sandboxId"]}))
                .await?;
        }
        self.starts_begun.remove(thread);
        if let Some(record) = record {
            self.store.remove(thread)?;
            if record.sandbox_id.is_some() {
                self.capacity.available();
            }
            self.store
                .record(json!({"event": "retired", "threadId": thread,
                "sandboxName": record.name, "sandboxId": record.sandbox_id}));
        }
        Ok(())
    }

    /// Places the thread's media under the boot's `media/`, which the entry moves to
    /// `/sandbox/media` read-only. Each item file is read from Studio in parts.
    pub(super) async fn place_media(
        &self,
        thread: &str,
        authority: &Authority,
        name: &str,
        id: &str,
        files: &boot::Files,
    ) -> Result<()> {
        let layout = self
            .api(json!({"action": "thread_media", "threadId": thread}))
            .await?;
        let dir = files.path("media");
        let written =
            crate::sandbox_media::write(&dir, layout, None, |media, rendition, offset| {
                self.api(json!({"action": "thread_media_part", "threadId": thread,
                "mediaId": media, "rendition": rendition, "offset": offset}))
            })
            .await?;
        self.placement
            .upload_tree(authority, name, id, &dir, &format!("{BOOT}/media"))
            .await?;
        self.store
            .record(json!({"event": "media_placed", "threadId": thread,
            "items": written.items, "skipped": written.skipped}));
        Ok(())
    }

    /// System names a checkpoint only when it came from another sandbox, so this
    /// one is fresh. Parts are fetched and uploaded one by one, before `ready`.
    pub(super) async fn place_code_checkpoint(
        &self,
        thread: &str,
        authority: &Authority,
        name: &str,
        id: &str,
        files: &boot::Files,
        activation: &Value,
    ) -> Result<()> {
        let Some(checkpoint) = activation.get("codeCheckpoint").filter(|c| c.is_object()) else {
            return Ok(());
        };
        let checkpoint_id = text(checkpoint, "id")?;
        let count = checkpoint["parts"]
            .as_u64()
            .context("checkpoint part count")?;
        anyhow::ensure!(
            (1..=crate::code_checkpoint::MAX_PARTS as u64).contains(&count),
            "checkpoint part count out of range"
        );
        let mut parts = Vec::new();
        for part in 0..count {
            parts.push(
                self.api(
                    json!({"action": "thread_code_checkpoint", "threadId": thread,
                    "checkpointId": checkpoint_id, "part": part}),
                )
                .await?,
            );
        }
        let directories = activation["restoreRepositories"].as_array().map(|repos| {
            repos
                .iter()
                .filter_map(|entry| entry["directory"].as_str())
                .map(|name| format!("repos/{name}"))
                .collect::<Vec<_>>()
        });
        boot::write_code_checkpoint(files, checkpoint, &parts, directories.as_deref())?;
        self.placement
            .upload_tree(
                authority,
                name,
                id,
                &files.path("code"),
                &format!("{BOOT}/code"),
            )
            .await?;
        self.store.record(
            json!({"event": "code_checkpoint_placed", "threadId": thread,
            "checkpointId": checkpoint_id, "bytes": checkpoint["size"], "parts": count}),
        );
        Ok(())
    }

    /// The previous generation's previews, each with its start command, so this boot's
    /// runtime starts them again. Uploaded before `ready`; nothing when there are none.
    pub(super) async fn place_previews(
        &self,
        thread: &str,
        authority: &Authority,
        name: &str,
        id: &str,
        files: &boot::Files,
        activation: &Value,
    ) -> Result<()> {
        let count = boot::write_previews(files, activation)?;
        if count == 0 {
            return Ok(());
        }
        let file = crate::preview_runtime::PREVIEWS;
        self.placement
            .upload(
                authority,
                name,
                id,
                &files.path(file),
                &format!("{BOOT}/{file}"),
            )
            .await?;
        self.store
            .record(json!({"event": "previews_placed", "threadId": thread, "previews": count}));
        Ok(())
    }
}

/// How the files on a thread's sandbox came to be there, as Studio is told with each
/// activation: a move copied them from another sandbox, the sandbox started empty, or the
/// owner cannot say. An older Studio ignores it.
fn disk_origin(record: &Record) -> Value {
    if record.disk_unsure {
        json!({"origin": "unknown"})
    } else if record.retained.get("workspaceTransferred") == Some(&Value::Bool(true)) {
        json!({"origin": "copied", "from": record.copied_from})
    } else {
        json!({"origin": "empty"})
    }
}

#[cfg(test)]
mod disk_origin_tests {
    use super::*;

    #[test]
    fn a_sandbox_says_where_its_files_come_from() {
        let mut record = Record::default();
        assert_eq!(disk_origin(&record), json!({"origin": "empty"}));
        // A move an earlier owner committed does not name its source.
        record
            .retained
            .insert("workspaceTransferred".into(), json!(true));
        assert_eq!(
            disk_origin(&record),
            json!({"origin": "copied", "from": null})
        );
        record.copied_from = Some("sandbox-1".into());
        assert_eq!(
            disk_origin(&record),
            json!({"origin": "copied", "from": "sandbox-1"})
        );
        record.disk_unsure = true;
        assert_eq!(disk_origin(&record), json!({"origin": "unknown"}));
    }
}

#[cfg(test)]
mod thread_provider_tests {
    use super::*;

    #[test]
    fn brokered_threads_keep_the_member_subscription() {
        let work = json!({"githubProviders":["github-repo-0123456789ab","vertex","github-user-0123456789ab","system-provider-0123456789abcdef0123456789abcdef","system-provider-invalid"]});
        // A model broker serves the thread's own calls: no model credentials, but the
        // member's coding subscription and GitHub providers still attach.
        assert_eq!(
            thread_providers(None, Vec::new(), Some("claude-sub-0123456789ab"), &work),
            [
                "claude-sub-0123456789ab",
                "github-repo-0123456789ab",
                "github-user-0123456789ab",
                "system-provider-0123456789abcdef0123456789abcdef"
            ]
        );
        assert_eq!(
            thread_providers(
                Some("vertex-local".into()),
                vec!["openrouter-0123456789ab".into()],
                None,
                &json!({})
            ),
            ["vertex-local", "openrouter-0123456789ab"]
        );
    }

    /// A Docker sandbox pushes and opens pull requests as the member: only the
    /// member's GitHub App user token attaches there, never the project's installation
    /// token, so git's credential helper finds no installation token to fall back to.
    /// The normal runtime keeps both.
    #[test]
    fn docker_threads_attach_only_the_member_github_user_token() {
        use crate::openshell::runtime::Runtime;
        let work = json!({"githubProviders":["github-repo-0123456789ab","github-user-0123456789ab","system-provider-0123456789abcdef0123456789abcdef"]});
        let providers =
            || thread_providers(None, Vec::new(), Some("claude-sub-0123456789ab"), &work);
        assert_eq!(
            docker_github_providers(Runtime::Docker, providers()),
            [
                "claude-sub-0123456789ab",
                "github-user-0123456789ab",
                "system-provider-0123456789abcdef0123456789abcdef"
            ]
        );
        assert_eq!(
            docker_github_providers(Runtime::Standard, providers()),
            providers()
        );
        // A member who never linked GitHub: no GitHub credential at all on Docker.
        let unlinked = json!({"githubProviders":["github-repo-0123456789ab"]});
        assert!(
            docker_github_providers(
                Runtime::Docker,
                thread_providers(None, Vec::new(), None, &unlinked)
            )
            .iter()
            .all(|name| !name.starts_with("github-"))
        );
    }
}
