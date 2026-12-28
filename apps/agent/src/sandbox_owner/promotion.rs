//! Durable workspace transfers for capability requests and workspace image updates.
use super::delivery::docker_move::MOVE_COPY_FAILURES;
use super::placement::{Authority, THREAD_TEMPLATE, WORKSPACE_TEMPLATE};
use super::promotion_transfer::{Pending, Transfer};
use super::state::{Promotion, PromotionCreate};
use super::{Create, Owner, Record, text, workspace_key};
use crate::openshell::runtime::Runtime;
use anyhow::{Context, Result, ensure};
use prost::Message;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) const HELPER: &str = "/usr/local/bin/kata-workspace";

/// Keep the original typed cause while putting its details before recovery context.
pub(super) fn transfer_recovery_error(
    error: anyhow::Error,
    recovery: anyhow::Error,
) -> anyhow::Error {
    let detail = format!("{error:#}; source recovery pending: {recovery:#}");
    error.context(detail)
}

/// The sandbox command around a controlled workload. `$1` is the command ID, `$2` the
/// workload argv as JSON.
///
/// The helper runs the workload in its own session (`__run-child <id>` leads its
/// process group). A sandbox stop sends SIGTERM only to this script's process group,
/// and OpenShell does not reach the helper's session, so without the trap the workload
/// never sees the signal: the stop waits out its grace period and kills it. The trap
/// passes the signal to each process of that group (the sandbox denies group signals),
/// waits for the group to end so the workload can save its work, and exits without
/// the hold. A cancellation (`kata-workspace kill`) or a normal exit still reaches the
/// hold, which keeps the transport alive so the owner can export the workspace. The
/// helper runs in the foreground, not as an async list, so the workload does not start
/// with SIGINT and SIGQUIT ignored; the stop signal reaches the helper's own `run`
/// process too, so the trap runs at once.
const WORKLOAD: &str = r#"id=$1 argv=$2
members() {
  for p in /proc/[0-9]*; do
    s=$(cat "$p/stat" 2>/dev/null) || continue
    set -- ${s##*") "}
    if [ "$1" != Z ] && [ "$3" = "$g" ]; then echo "${p#/proc/}"; fi
  done
}
stop() {
  g=
  for p in /proc/[0-9]*; do
    if tr '\0' '\n' 2>/dev/null <"$p/cmdline" | grep -A1 -xF __run-child | grep -qxF "$id"; then
      g=${p#/proc/}
    fi
  done
  if [ -n "$g" ]; then
    for pid in $(members); do
      [ "$pid" = "$g" ] || kill -s "$1" "$pid" 2>/dev/null || :
    done
    while [ -n "$(members)" ]; do sleep 0.1; done
  fi
  exit "$2"
}
trap 'stop TERM 143' TERM
trap 'stop INT 130' INT
/usr/local/bin/kata-workspace run "$id" "$argv"
exec /usr/local/bin/kata-workspace hold "$id""#;

/// Keep the transport alive after the controlled workload stops so the owner can export it.
pub(super) fn command(name: &str, argv: &[String]) -> Result<Vec<String>> {
    let digest = Sha256::digest(name.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    let id = uuid::Uuid::from_bytes(bytes);
    Ok(vec![
        "/bin/sh".into(),
        "-c".into(),
        WORKLOAD.into(),
        "system-workload".into(),
        id.to_string(),
        serde_json::to_string(argv)?,
    ])
}

/// Transfer preserves mutable runtime state, while these two directories belong to
/// the destination image when it carries its own agent. Keep their snapshot until the
/// owner commits the transfer. An image that takes a delivered agent seeds none: its
/// entry installs the delivered definitions at every boot.
pub(super) fn definition_command(snapshot: &str, restore: bool) -> Vec<String> {
    let script = if restore {
        r#"test -f "$1/ready"
if [ -d "$1/compile" ]; then
    rm -rf "$2/.adam/compile" "$2/.adam/discovery"
    cp -a "$1/compile" "$2/.adam/compile"
    cp -a "$1/discovery" "$2/.adam/discovery"
fi"#
    } else {
        r#"if [ ! -f "$1/ready" ]; then
    rm -rf "$1"
    mkdir -m 700 "$1"
    if [ -d "$2/.adam/compile" ]; then
        cp -a "$2/.adam/compile" "$1/compile"
        cp -a "$2/.adam/discovery" "$1/discovery"
    fi
    touch "$1/ready"
fi"#
    };
    vec![
        "sh".into(),
        "-ec".into(),
        script.into(),
        "sh".into(),
        snapshot.into(),
        "/sandbox".into(),
    ]
}

/// Where a transfer keeps the destination image's own definitions until it commits:
/// in the workspace, under a name the workspace helper keeps out of every export and
/// import. The snapshot then lasts exactly as long as the files an import replaces,
/// so a target that restarts between two copies cannot lose it and take the
/// source's definitions for its own.
pub(super) fn definitions_snapshot(operation: &str) -> String {
    format!("/sandbox/.system-import-definitions-{operation}")
}

/// OpenShell's `REQUEST_OUTCOME_UNCERTAIN`: it admitted this request identity earlier
/// and never confirmed its result, and it refuses every replay of it.
pub(super) fn admitted_without_outcome(error: &anyhow::Error) -> bool {
    super::refused_replay(error)
        && format!("{error:#}")
            .contains("request is admitted but has no confirmed replayable success")
}

/// Studio takes a loss reason of at most this many bytes.
const LOST_REASON_MAX: usize = 200;

/// Why a sandbox whose move its own helper refused is replaced, within Studio's bound
/// for a loss reason (Foundry, 29 Nov 2026: a longer one was refused with "Provide
/// bounded reason." and the replacement never started).
pub(super) fn replacement_reason(cause: &str) -> String {
    let mut reason = format!(
        "Docker requested; this sandbox cannot copy its workspace, so it is replaced on Docker from its last checkpoint: {cause}"
    );
    if reason.len() > LOST_REASON_MAX {
        let mut end = LOST_REASON_MAX;
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        reason.truncate(end);
    }
    reason
}

/// The create request identity for a target of a move with its own `identity`
/// (`Promotion::identity`); without one, the source and the name alone, as before.
pub(super) fn creation_operation_for(
    source_id: &str,
    target_name: &str,
    identity: Option<&str>,
) -> String {
    let seed = match identity {
        Some(identity) => format!("{source_id}/{target_name}/{identity}"),
        None => format!("{source_id}/{target_name}"),
    };
    let digest = Sha256::digest(seed.as_bytes());
    let mut operation = [0u8; 16];
    operation.copy_from_slice(&digest[..16]);
    uuid::Uuid::from_bytes(operation).to_string()
}

/// The name of the move's next target (`cleanup::next_target_name`): never the
/// source's name or a name of a workspace it replaced.
pub(super) fn next_target(source: &Record, intent: &Promotion) -> Result<String> {
    let replaced: Vec<String> = source
        .replaced
        .iter()
        .filter_map(|old| old["name"].as_str().map(str::to_owned))
        .collect();
    let mut taken: Vec<&str> = replaced.iter().map(String::as_str).collect();
    taken.push(&source.name);
    super::cleanup::next_target_name(
        &intent.target_name,
        intent.generation,
        intent.identity.is_some(),
        &taken,
    )
}

fn access_origin(endpoint: &str) -> Result<String> {
    let url = url::Url::parse(endpoint)?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "promotion access endpoint must be a credential-free origin"
    );
    Ok(url.origin().ascii_serialization())
}

impl Owner {
    /// The create for a move to Docker, or for an image refresh in place.
    #[cfg(test)]
    pub(super) fn promotion_create(
        &self,
        source: &Record,
        work: &serde_json::Value,
        workspace: bool,
        target_name: &str,
        image_update: bool,
    ) -> Result<PromotionCreate> {
        let mut target = source
            .authority
            .clone()
            .context("source authority missing")?;
        if !image_update {
            target.size = self.docker_size(&target);
            target.runtime = Runtime::Docker;
        }
        self.promotion_create_for(source, work, workspace, target_name, target, None)
    }

    /// The create that places `source`'s workspace at `authority`.
    pub(super) fn promotion_create_for(
        &self,
        source: &Record,
        work: &serde_json::Value,
        workspace: bool,
        target_name: &str,
        authority: Authority,
        identity: Option<&str>,
    ) -> Result<PromotionCreate> {
        let source_id = source
            .sandbox_id
            .as_deref()
            .context("source identity missing")?;
        let role = if workspace {
            super::agent_bundle::Role::Workspace
        } else {
            super::agent_bundle::Role::Thread
        };
        Ok(PromotionCreate {
            request_id: creation_operation_for(source_id, target_name, identity),
            target_name: target_name.to_owned(),
            template: authority.size.template(if workspace {
                WORKSPACE_TEMPLATE
            } else {
                THREAD_TEMPLATE
            }),
            policy: self
                .config
                .placement_policy(authority.runtime, workspace)?
                .encode_to_vec(),
            providers: self.environment_providers(work, workspace, &authority),
            command: command(target_name, &super::agent_bundle::command(role))?,
            authority,
            access_origin: access_origin(&self.config.sandbox_access)?,
            workspace: self.config.sandbox_workspace.clone(),
            reusable: true,
        })
    }

    /// Whether the record's files fit one copy by the pinned helper's rules
    /// (`Placement::measure_workspace`), without stopping the workspace.
    pub(super) async fn measure_workspace(&self, record: &Record) -> Result<()> {
        self.placement
            .measure_workspace(
                record
                    .authority
                    .as_ref()
                    .context("placement authority missing")?,
                &record.name,
                record
                    .sandbox_id
                    .as_deref()
                    .context("placement identity missing")?,
            )
            .await
    }

    pub(super) async fn preflight_workspace(&self, record: &Record) -> Result<()> {
        self.placement
            .preflight_workspace(
                record
                    .authority
                    .as_ref()
                    .context("placement authority missing")?,
                &record.name,
                record
                    .sandbox_id
                    .as_deref()
                    .context("placement identity missing")?,
            )
            .await
    }

    /// The gateway refused the move's create (`FailedPrecondition`) and placed nothing
    /// under its name: a policy it rejects, or an earlier admission of the same request
    /// that never succeeded. It never accepts that request identity again, and the
    /// identity follows from the target name (`creation_operation_for`), so replaying it
    /// can never move the sandbox. The same holds for a saved create whose policy is
    /// no longer the operator's: access denies it on every attempt. The next attempt
    /// takes the next name and a create built afresh, with the policy and providers
    /// the owner has now.
    fn renew_refused_promotion(
        &mut self,
        key: &str,
        source: &Record,
        work: &Value,
        mut intent: Promotion,
        target_authority: Authority,
        refusal: bool,
    ) -> Result<()> {
        let refused = intent.target_name.clone();
        intent.target_name = next_target(source, &intent)?;
        if refusal {
            intent.refused_creates = intent.refused_creates.saturating_add(1);
        }
        intent.create = Some(self.promotion_create_for(
            source,
            work,
            key.starts_with("workspace:"),
            &intent.target_name,
            target_authority,
            intent.identity.as_deref(),
        )?);
        let renewed = intent.target_name.clone();
        self.store.update(key, |r| Record {
            promotion: Some(intent),
            ..r
        })?;
        self.store
            .record(json!({"event":"promotion_create_renewed","subject":key,
            "refused":refused,"sandboxName":renewed}));
        Ok(())
    }

    /// The gateway refused to replay the move's create, yet a sandbox stands under
    /// the target name: the create was admitted and its answer was lost, as when the
    /// gateway restarted mid-create (Foundry, 27 November). The original request can
    /// never resolve it, so it would loop forever. Only this move creates sandboxes under
    /// its own target name, so the sandbox is recorded as the move's target, marked not
    /// reusable, and the next attempt deletes it and takes the next name.
    fn adopt_orphaned_target(
        &mut self,
        key: &str,
        mut intent: Promotion,
        sandbox_id: &str,
    ) -> Result<()> {
        intent.target_id = Some(sandbox_id.to_owned());
        if let Some(create) = intent.create.as_mut() {
            create.reusable = false;
        }
        let name = intent.target_name.clone();
        self.store.update(key, |r| Record {
            promotion: Some(intent),
            ..r
        })?;
        self.store
            .record(json!({"event":"promotion_target_orphaned","subject":key,
            "sandboxName":name,"sandboxId":sandbox_id}));
        Ok(())
    }

    pub(super) async fn promote(&mut self, work: &serde_json::Value) -> Result<()> {
        let workspace = work["kind"] == "workspace";
        let key = if workspace {
            workspace_key(text(work, "projectId")?)
        } else {
            text(work, "threadId")?.to_owned()
        };
        if self.settle_promotion(work, &key).await? {
            return Ok(());
        }
        // Save-error retries must not treat an in-memory request or ID as durable.
        self.store.update(&key, |record| record)?;
        // A copy can fail without this loop settling its task: the owner stopped
        // first, or the task was dropped while its workspace was not wanted. The
        // task noted the failure; the record must hold it before reuse is decided.
        self.adopt_failed_copy(&key)?;
        let source = self.store.get(&key)?.clone();
        let mut intent = source
            .promotion
            .clone()
            .context("promotion intent missing")?;
        if intent.refused_targets.len() >= MOVE_COPY_FAILURES {
            return Err(super::backoff::Exhausted(format!(
                "the workspace copy failed into {} sandboxes in a row; the move stopped",
                intent.refused_targets.len()
            ))
            .into());
        }
        let source_authority = source
            .authority
            .clone()
            .context("source authority missing")?;
        let image_update = intent.workspace_image_revision.is_some();
        ensure!(
            image_update || intent.step_up || source_authority.runtime == Runtime::Standard,
            "only normal sandboxes are promoted"
        );
        if image_update {
            ensure!(workspace, "only workspace images are refreshed");
            ensure!(
                self.config.workspace_image_revision.is_some(),
                "workspace image revision missing"
            );
        }
        let stale_image =
            image_update && intent.workspace_image_revision != self.config.workspace_image_revision;
        let source_id = source
            .sandbox_id
            .as_deref()
            .context("source sandbox identity missing")?;
        let target_authority = intent.target(&source_authority);
        ensure!(
            intent.target_name != source.name,
            "promotion target name matches the authoritative source"
        );
        ensure!(
            intent.target_id.as_deref() != Some(source_id),
            "promotion target identity matches the authoritative source"
        );
        let retained = self
            .placement
            .sandbox(&source_authority, &source.name)
            .await?
            .context("promotion source is absent; preserve its destination")?;
        ensure!(
            retained.id == source_id && retained.phase != super::placement::Phase::Deleting,
            "promotion source changed or is deleting; preserve its destination"
        );
        self.release_source_providers(work, &key, &source, &source_authority, source_id)
            .await;
        if let Some(pending) = &source.pending_deletion {
            ensure!(
                pending.name == intent.target_name
                    && intent.target_id.as_deref() == Some(pending.sandbox_id.as_str()),
                "promotion cleanup journal does not match the recorded target"
            );
        }
        let operation = intent.operation(source_id);
        if let Some(create) = &intent.create {
            ensure!(
                create.target_name == intent.target_name
                    && create.request_id == operation
                    && create.authority == target_authority
                    && create.access_origin == access_origin(&self.config.sandbox_access)?
                    && create.workspace == self.config.sandbox_workspace,
                "promotion create identity or authority changed"
            );
        }
        let observed = self
            .placement
            .sandbox(&target_authority, &intent.target_name)
            .await?;
        // It runs, also when the owner stopped before it noted that: its wait is over.
        if let Some(target) = &observed
            && target.phase == super::placement::Phase::Ready
            && intent.target_id.as_deref() == Some(target.id.as_str())
        {
            self.end_capacity_wait(&key, &target.id);
            intent.capacity_wait = None;
        }
        // An owner restart can cut a copy short; the owner restarts at every release.
        // An attempt can also end before its copy, when the source is not ready.
        // The recorded target then takes the next copy: the import replaces every file
        // of the workspace and the copy is compared with the source before it commits,
        // so what the cut copy left cannot reach the result. Reuse needs all of:
        // - this target's identity is recorded, and the provider shows that identity
        //   under its name, placed and not failed, completed or deleting. A thread's
        //   target whose start deadline passed while it waited is started again;
        // - no deletion of it is journaled, since the provider may have accepted one;
        // - it was planned for the image the owner now installs;
        // - no copy into it has failed (`PromotionCreate::reusable`).
        // Every other recorded or observed target is deleted and replaced by a new
        // name, as before.
        let reusable = !stale_image
            && source.pending_deletion.is_none()
            && intent.create.as_ref().is_some_and(|create| create.reusable)
            && observed.as_ref().is_some_and(|target| {
                let start_timed_out = !workspace
                    && target.phase == super::placement::Phase::Failed
                    && target.trouble == Some(super::placement::Trouble::StartTimedOut);
                intent.target_id.as_deref() == Some(target.id.as_str())
                    && (start_timed_out
                        || matches!(
                            target.phase,
                            super::placement::Phase::Provisioning
                                | super::placement::Phase::Starting
                                | super::placement::Phase::Ready
                                | super::placement::Phase::Stopped
                        ))
            });
        let discard_target = !reusable
            && (observed.is_some()
                || intent.target_id.is_some()
                || source.pending_deletion.is_some()
                || stale_image);
        if let Some(target) = &observed {
            ensure!(
                target.id != source_id,
                "promotion target identity matches the authoritative source"
            );
            ensure!(
                intent.target_id.as_ref().is_none_or(|id| id == &target.id),
                "promotion target identity changed"
            );
        }
        if intent.target_id.is_none() {
            // From here a create may be sent: the move can no longer be dropped unresolved.
            if intent.admission_started == Some(false) {
                intent.admission_started = Some(true);
                self.store.update(&key, |r| Record {
                    promotion: Some(intent.clone()),
                    ..r
                })?;
            }
            let create = intent.create.as_ref().context(
                "promotion create request is unavailable; preserve the uncertain target",
            )?;
            let policy =
                system_sandbox_placement_policy::SandboxPolicy::decode(create.policy.as_slice())?;
            ensure!(
                policy.encode_to_vec() == create.policy,
                "promotion policy bytes changed during decoding"
            );
            // A saved create can go stale while a move waits, and access then denies it
            // on every attempt: a release changed the operator's placement policy
            // ("placement differs from the operator-pinned template and policy"), or a
            // provider it lists was revoked or unselected (Studio's placement check
            // refuses any provider that is not selected). Nothing is placed under its
            // name, so the move takes the next name with today's policy and providers.
            let current = self
                .config
                .placement_policy(create.authority.runtime, workspace)?
                .encode_to_vec();
            let providers = self.environment_providers(work, workspace, &create.authority);
            let same_providers = providers.len() == create.providers.len()
                && providers
                    .iter()
                    .all(|provider| create.providers.contains(provider));
            if observed.is_none() && (create.policy != current || !same_providers) {
                return self.renew_refused_promotion(
                    &key,
                    &source,
                    work,
                    intent,
                    target_authority,
                    false,
                );
            }
            let command = create
                .command
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let admitted = self
                .placement
                .admit_create(
                    &create.authority,
                    &Create {
                        request_id: Some(&create.request_id),
                        name: &create.target_name,
                        template: &create.template,
                        policy: &policy,
                        providers: &create.providers,
                        command: &command,
                    },
                )
                .await;
            let admitted = match admitted {
                Ok(admitted) => admitted,
                Err(error) if super::refused_replay(&error) => {
                    match observed.as_ref() {
                        None => self.renew_refused_promotion(
                            &key,
                            &source,
                            work,
                            intent,
                            target_authority,
                            true,
                        )?,
                        // Only a refusal that says this very request was admitted proves
                        // the sandbox under its name is the move's own; any other refusal
                        // (no capacity, a rejected policy) leaves an unproven sandbox alone.
                        Some(found) if admitted_without_outcome(&error) => {
                            self.adopt_orphaned_target(&key, intent, &found.id)?
                        }
                        Some(_) => {}
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            // A name lookup is not ownership. An unrecorded allocation must be
            // resolved by the original admitted create, including after an image change.
            ensure!(
                admitted.sandbox_id != source_id,
                "promotion target identity matches the authoritative source"
            );
            ensure!(
                observed
                    .as_ref()
                    .is_none_or(|found| found.id == admitted.sandbox_id),
                "promotion create resolved a different target identity"
            );
            intent.target_id = Some(admitted.sandbox_id.clone());
            intent.refused_creates = 0;
            self.store.update(&key, |r| {
                let start_image = if discard_target {
                    r.start_image.clone()
                } else {
                    admitted.start_image.map(|report| super::state::StartImage {
                        sandbox_id: admitted.sandbox_id,
                        report,
                        // Only a move to Docker reads as one; a step-up keeps its runtime.
                        promoted: !image_update && !intent.step_up,
                    })
                };
                Record {
                    promotion: Some(intent.clone()),
                    start_image,
                    ..r
                }
            })?;
        }
        if discard_target {
            self.delete_before_reallocation(
                &key,
                &target_authority,
                &intent.target_name,
                intent
                    .target_id
                    .as_deref()
                    .context("target identity missing")?,
            )
            .await?;
            intent.target_name = next_target(&source, &intent)?;
            intent.target_id = None;
            if stale_image {
                intent.workspace_image_revision = self.config.workspace_image_revision.clone();
            }
            intent.create = Some(self.promotion_create_for(
                &source,
                work,
                workspace,
                &intent.target_name,
                target_authority.clone(),
                intent.identity.as_deref(),
            )?);
            self.store.update(&key, |r| Record {
                promotion: Some(intent),
                start_image: None,
                ..r
            })?;
            return Ok(());
        }
        if reusable {
            self.store
                .record(json!({"event":"promotion_target_reused","subject":key,
                "sandboxName":intent.target_name,"sandboxId":intent.target_id}));
        }
        // Admission and identity are durable before any long-running provider work.
        let source = self.store.get(&key)?.clone();
        let transfer = Transfer {
            placement: self.placement.clone(),
            source: source.clone(),
            intent,
            target_authority,
            failed_copies: self.failed_copies.clone(),
        };
        self.promotions.insert(
            key,
            Pending {
                work: work.clone(),
                source,
                task: tokio::spawn(transfer.run()),
            },
        );
        Ok(())
    }

    /// Detach from a move's source, and from the sandboxes it retains as replaced, the
    /// managed providers its environment no longer wants, once per provider revision. A move can retry for days while its source
    /// cannot start, and the source keeps what it was created with: hosted, 1 Dec 2026,
    /// a team's revoked OpenRouter connection stayed attached to such a source, and
    /// OpenShell refused to delete it. A failure is recorded and tried at the next
    /// attempt; it never holds the move.
    async fn release_source_providers(
        &mut self,
        work: &Value,
        key: &str,
        source: &Record,
        authority: &super::placement::Authority,
        source_id: &str,
    ) {
        let Some(revision) = super::providers::revision(work) else {
            return;
        };
        let memo = format!("{key}/move-source/{source_id}");
        if self.released_stopped_providers.get(&memo) == Some(&revision) {
            return;
        }
        let keep = self.environment_providers(work, work["kind"] == "workspace", authority);
        let installation = self.config.model_provider.as_deref();
        let released = self
            .placement
            .release_absent_providers(authority, &source.name, source_id, &keep, installation)
            .await;
        // The sandboxes it replaced and still retains hold theirs too.
        self.release_replaced(key, keep);
        match released {
            Ok(()) => {
                self.released_stopped_providers.insert(memo, revision);
            }
            Err(error) => self.store.record(json!({
                "event": "promotion_source_release_pending", "subject": key,
                "sandboxName": source.name, "error": format!("{error:#}")
            })),
        }
    }

    pub(super) async fn settle_promotion(&mut self, work: &Value, key: &str) -> Result<bool> {
        let Some(pending) = self.promotions.get(key) else {
            return Ok(false);
        };
        if !pending.task.is_finished() {
            return Ok(true);
        }
        let pending = self
            .promotions
            .remove(key)
            .context("promotion task missing")?;
        let current = pending.current(work, self.store.records.get(key));
        // The task decided from the failed step's own error whether its target may
        // take another copy. A task that ended without an answer leaves none.
        let (result, target_usable, target_started) = match pending.task.await {
            Ok(Ok(())) => (Ok(()), true, true),
            Ok(Err(failed)) => (
                Err(failed.error),
                failed.target_usable,
                failed.target_started,
            ),
            Err(error) => (
                Err(anyhow::Error::new(error).context("promotion task failed")),
                false,
                false,
            ),
        };
        if target_started
            && let Some(intent) = &pending.source.promotion
            && let Some(target_id) = &intent.target_id
        {
            self.end_capacity_wait(key, target_id);
        }
        let target_usable = target_usable
            && pending
                .source
                .promotion
                .as_ref()
                .is_none_or(|intent| self.bound_capacity_wait(key, intent, &result));
        if !target_usable
            && let Some(intent) = &pending.source.promotion
            && let Some(target_id) = &intent.target_id
            && let Err(error) = self.forbid_target_reuse(key, &intent.target_name, target_id)
        {
            // The task's note stays, so the next attempt records it before it
            // decides. If that note is missing too, the target is reused: its copy is
            // compared with the source before it commits, so only the fresh start is
            // lost.
            self.store
                .record(json!({"event":"promotion_target_reuse_not_cleared",
                "subject":key,"error":format!("{error:#}")}));
        }
        if let Some(intent) = &pending.source.promotion
            && let Err(error) = self.count_unready_source(key, intent, &result)
        {
            self.store
                .record(json!({"event":"promotion_unready_source_not_counted",
                "subject":key,"error":format!("{error:#}")}));
        }
        // Keep an interrupted copy journaled for the next reconciliation. Changed
        // desired state can never activate the generation captured by this task.
        if current {
            result?;
            self.commit_promotion(work, key, pending.source).await?;
        }
        Ok(true)
    }

    /// Counts an attempt that ended because the source could not be started, in the
    /// record, so the count survives an owner restart; any other outcome ends the run.
    /// Does nothing when the record plans another target by now.
    fn count_unready_source(
        &mut self,
        key: &str,
        attempted: &Promotion,
        result: &Result<()>,
    ) -> Result<()> {
        let unready = result.as_ref().err().is_some_and(|error| {
            error
                .downcast_ref::<super::promotion_transfer::SourceNotReady>()
                .is_some()
        });
        let Some(planned) = self
            .store
            .records
            .get(key)
            .and_then(|record| record.promotion.as_ref())
        else {
            return Ok(());
        };
        if planned.target_name != attempted.target_name
            || planned.target_id != attempted.target_id
            || (!unready && planned.unready_sources == 0)
        {
            return Ok(());
        }
        self.store.update(key, |record| Record {
            promotion: record.promotion.map(|intent| Promotion {
                unready_sources: if unready {
                    intent.unready_sources.saturating_add(1)
                } else {
                    0
                },
                ..intent
            }),
            ..record
        })?;
        Ok(())
    }

    /// Whether an attempt whose target waits for a node still leaves the target usable. A
    /// thread's always does: a wait is no failed copy, and three failed copies cost the
    /// thread its source, which holds its files. Its move ends after `MOVE_WAIT` instead,
    /// and the source stays (`Owner::end_waiting_move`). A workspace's image update
    /// waits for [`CAPACITY_WINDOW`] from the first such attempt, while the cluster adds a
    /// node. Hosted p55f, 1 Dec 2026: three targets in a row waited for a node the
    /// autoscaler was still adding, each counted as a failed copy, and the update gave
    /// up. Past the window the wait counts as a failed copy into that target. Any other
    /// outcome ends the wait; for a thread only one that got past the target's start does,
    /// so that a source or a gateway that was busy in between cannot extend it. The start
    /// of the wait is saved in the move, so an owner restart (one that runs out of memory
    /// restarts every minute) cannot extend it either. Nor can a new target: on a cluster
    /// OpenShell deletes a target that found no node for about five minutes, and a move
    /// that began to count again with each one never ended (24 December 2026: eleven
    /// targets in an hour).
    pub(super) fn bound_capacity_wait(
        &mut self,
        key: &str,
        intent: &Promotion,
        result: &Result<()>,
    ) -> bool {
        let Some(target) = intent.target_id.clone() else {
            return true;
        };
        let waiting = result.as_ref().err().is_some_and(|error| {
            super::backoff::awaiting_capacity(error)
                || error.downcast_ref::<super::backoff::StartWait>().is_some()
        });
        let saved = self
            .store
            .records
            .get(key)
            .and_then(|record| record.promotion.as_ref())
            .filter(|planned| planned.target_id.as_deref() == Some(target.as_str()))
            .and_then(|planned| planned.capacity_wait.clone());
        let now = super::workspace::image::now();
        let workspace = key.starts_with("workspace:");
        // An attempt that leaves the target usable failed before or at its start, or was
        // refused for the calls of that minute.
        let kept = waiting || (!workspace && result.is_err());
        let since = match (&saved, waiting) {
            (Some(wait), _) if kept => Some(wait.since),
            (None, true) => Some(now),
            _ => None,
        };
        let passed_on = saved.as_ref().is_some_and(|wait| wait.target_id != target);
        if passed_on || saved.as_ref().map(|wait| wait.since) != since {
            self.save_capacity_wait(key, &target, since);
        }
        let Some(since) = since.filter(|_| waiting) else {
            return true;
        };
        let waited = now.saturating_sub(since);
        let window = if workspace {
            super::CAPACITY_WINDOW
        } else {
            super::delivery::docker_move::MOVE_WAIT
        };
        let within = waited < window.as_secs();
        self.store
            .record(json!({"event": "promotion_target_waiting_for_capacity",
            "subject": key, "sandboxName": intent.target_name, "sandboxId": target,
            "waitedSeconds": waited, "withinWindow": within}));
        if !workspace {
            return true;
        }
        if !within {
            self.save_capacity_wait(key, &target, None);
        }
        within
    }

    /// Ends the move's wait for a node when its planned target ran: one that is lost later
    /// waits anew.
    fn end_capacity_wait(&mut self, key: &str, target: &str) {
        let waits = self.store.records.get(key).is_some_and(|record| {
            record
                .promotion
                .as_ref()
                .is_some_and(|intent| intent.capacity_wait.is_some())
        });
        if waits {
            self.save_capacity_wait(key, target, None);
        }
    }

    /// Saves, or with `None` clears, the wait for a node of the move's planned target.
    /// Does nothing when the record plans another target by now.
    fn save_capacity_wait(&mut self, key: &str, target: &str, since: Option<u64>) {
        let planned = self.store.records.get(key).is_some_and(|record| {
            record
                .promotion
                .as_ref()
                .is_some_and(|intent| intent.target_id.as_deref() == Some(target))
        });
        if !planned {
            return;
        }
        let saved = self.store.update(key, |record| Record {
            promotion: record.promotion.map(|intent| Promotion {
                capacity_wait: since.map(|since| super::state::CapacityWait {
                    target_id: target.to_owned(),
                    since,
                }),
                ..intent
            }),
            ..record
        });
        if let Err(error) = saved {
            self.store
                .record(json!({"event": "promotion_capacity_wait_unsaved",
                "subject": key, "error": format!("{error:#}")}));
        }
    }

    /// Records a failed copy that its transfer task noted and this loop did not settle.
    fn adopt_failed_copy(&mut self, key: &str) -> Result<()> {
        let Some((target_name, Some(target_id))) = self
            .store
            .get(key)?
            .promotion
            .as_ref()
            .map(|intent| (intent.target_name.clone(), intent.target_id.clone()))
        else {
            return Ok(());
        };
        if !self.failed_copies.noted(&target_name, &target_id) {
            return Ok(());
        }
        self.forbid_target_reuse(key, &target_name, &target_id)
    }

    /// A copy into this target failed: the next attempt deletes the target and
    /// copies into a new one, also after an owner restart. Does nothing when the
    /// record plans another target by now.
    fn forbid_target_reuse(&mut self, key: &str, target_name: &str, target_id: &str) -> Result<()> {
        let planned = self.store.records.get(key).is_some_and(|record| {
            record.promotion.as_ref().is_some_and(|intent| {
                intent.target_name == target_name && intent.target_id.as_deref() == Some(target_id)
            })
        });
        if planned {
            self.store.update(key, |record| Record {
                promotion: record.promotion.map(|mut intent| {
                    if !intent.refused_targets.iter().any(|id| id == target_id) {
                        intent.refused_targets.push(target_id.to_owned());
                    }
                    Promotion {
                        create: intent.create.map(|create| PromotionCreate {
                            reusable: false,
                            ..create
                        }),
                        ..intent
                    }
                }),
                ..record
            })?;
        }
        self.failed_copies.clear(target_name, target_id);
        Ok(())
    }

    async fn commit_promotion(&mut self, work: &Value, key: &str, source: Record) -> Result<()> {
        let workspace = work["kind"] == "workspace";
        let intent = source
            .promotion
            .as_ref()
            .context("promotion intent missing")?;
        let image_update = intent.workspace_image_revision.is_some();
        let source_authority = source
            .authority
            .as_ref()
            .context("source authority missing")?;
        let source_id = source
            .sandbox_id
            .as_deref()
            .context("source identity missing")?;
        let target_id = intent
            .target_id
            .as_deref()
            .context("target identity missing")?;
        let target_authority = intent.target(source_authority);
        let operation = intent.operation(source_id);
        let definitions = definitions_snapshot(&operation);
        let mut retained = source.clone();
        retained.promotion = None;
        retained.pending_deletion = None;
        retained.replaced.clear();
        let mut replaced = source.replaced.clone();
        let mut retired = serde_json::to_value(retained)?;
        // The target holds the source's files, compared before this commit.
        super::cleanup::mark_copied(&mut retired);
        replaced.push(retired);
        let mut target = Record {
            name: intent.target_name.clone(),
            creation_request_id: Some(operation),
            sandbox_id: Some(target_id.to_owned()),
            authority: Some(target_authority.clone()),
            promotion: None,
            pending_deletion: self.store.get(key)?.pending_deletion.clone(),
            workspace_image_revision: intent
                .workspace_image_revision
                .clone()
                .or_else(|| source.workspace_image_revision.clone()),
            image_behind_since: None,
            image_update_held: None,
            // It holds the source's files.
            never_started: false,
            copied_from: Some(source_id.to_owned()),
            replaced,
            // Recorded with the target's creation, after `source` was read.
            start_image: self.store.get(key)?.start_image.clone(),
            ..source.clone()
        };
        target
            .retained
            .insert("workspaceTransferred".into(), json!(true));
        // The copy carried the source's published provider references, which resolve
        // only in the source sandbox: Foundry, 1 Dec 2026, a thread moved to Docker sent
        // them for two minutes and its Claude and Codex calls were refused. The target's
        // own references are published before it can become active, so a failure leaves
        // the move to retry.
        super::providers::publish_references(
            self.placement.as_ref(),
            &target_authority,
            &intent.target_name,
            target_id,
            work,
        )
        .await
        .context("publish the moved sandbox's provider references")?;
        // Only a fully copied, checked destination can become the durable active record.
        self.store.put(key, target)?;
        let event = if image_update {
            "workspace_image_updated"
        } else if intent.step_up {
            "size_step_up_committed"
        } else {
            "docker_promotion_committed"
        };
        self.store.record(json!({"event":event,"subject":key,"sandboxId":target_id,"interruptedCommands":intent.requests,"automaticReplay":false}));
        // The source is no longer writable; cleanup retries use the retained record.
        if let Err(error) = self.stop_replaced_workspace_compute(key).await {
            self.store.record(json!({"event":"docker_source_stop_pending","subject":key,"error":error.to_string()}));
        }
        if image_update
            && let Err(error) = self
                .placement
                .exec(
                    &target_authority,
                    &intent.target_name,
                    target_id,
                    vec!["rm".into(), "-rf".into(), definitions],
                    vec![],
                )
                .await
        {
            self.store.record(json!({"event":"image_definition_cleanup_pending","subject":key,"error":error.to_string()}));
        }
        if workspace {
            self.boot_workspace(text(work, "projectId")?, target_id, intent.generation)
                .await?;
        } else {
            self.start_thread(key, target_id, intent.generation).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workloads_are_cancellable_without_ending_the_transport() {
        let argv = super::super::agent_bundle::command(super::super::agent_bundle::Role::Thread);
        let command = command("tm-test", &argv).unwrap();
        assert_eq!(&command[..2], ["/bin/sh", "-c"]);
        assert!(command[2].contains("kata-workspace run"));
        assert!(command[2].contains("exec /usr/local/bin/kata-workspace hold"));
        // A stop's SIGTERM reaches the helper's session through the trap.
        assert!(command[2].contains("trap 'stop TERM 143' TERM"));
        assert_eq!(command[3], "system-workload");
        assert!(uuid::Uuid::parse_str(&command[4]).is_ok());
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&command[5]).unwrap(),
            argv
        );
        assert_eq!(command, super::command("tm-test", &argv).unwrap());
    }

    #[test]
    fn image_definitions_survive_transfer_retries_without_replacing_session_state() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sandbox");
        let snapshot = temp.path().join("snapshot");
        for name in ["compile", "discovery", "sessions"] {
            std::fs::create_dir_all(root.join(".adam").join(name)).unwrap();
        }
        let compiled = root.join(".adam/compile/compiled-agent-manifest.json");
        let discovery = root.join(".adam/discovery/agent-discovery-manifest.json");
        let session = root.join(".adam/sessions/current");
        std::fs::write(&compiled, "new compiled definition").unwrap();
        std::fs::write(&discovery, "new discovery definition").unwrap();
        // A partially written snapshot from a failed attempt is replaced safely.
        std::fs::create_dir_all(snapshot.join("compile")).unwrap();
        std::fs::write(snapshot.join("compile/partial"), "partial").unwrap();
        let execute = |restore| {
            let mut arguments = definition_command(snapshot.to_str().unwrap(), restore);
            arguments[5] = root.to_str().unwrap().to_owned();
            assert!(
                std::process::Command::new(&arguments[0])
                    .args(&arguments[1..])
                    .status()
                    .unwrap()
                    .success()
            );
        };
        execute(false);
        std::fs::write(&compiled, "old source definition").unwrap();
        std::fs::write(&discovery, "old source discovery").unwrap();
        std::fs::write(&session, "retained session").unwrap();
        // After interruption, staging must never overwrite the image snapshot.
        execute(false);
        execute(true);
        execute(true);
        assert_eq!(
            std::fs::read_to_string(compiled).unwrap(),
            "new compiled definition"
        );
        assert_eq!(
            std::fs::read_to_string(discovery).unwrap(),
            "new discovery definition"
        );
        assert_eq!(
            std::fs::read_to_string(session).unwrap(),
            "retained session"
        );
        assert!(!snapshot.join("compile/partial").exists());
    }

    #[test]
    fn existing_promotion_records_keep_the_docker_destination() {
        let intent: Promotion = serde_json::from_value(json!({
            "targetName":"next", "targetId":null, "generation":4, "requests":[]
        }))
        .unwrap();
        assert!(intent.workspace_image_revision.is_none());
    }
}
