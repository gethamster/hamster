//! In-flight workspace placement steps keep slow provider calls off the owner loop.
use crate::sandbox_owner::{
    Owner, Record,
    placement::{Phase, Placement},
    providers::Connections,
    state::workspace_key,
    text,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::task::JoinHandle;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::sandbox_owner) enum Action {
    Reboot,
    Start,
    Wake,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Stop,
    Start,
}

pub(in crate::sandbox_owner) struct Pending {
    work: Value,
    record: Record,
    action: Action,
    step: Step,
    pub task: JoinHandle<Result<Option<Phase>>>,
}

impl Pending {
    fn new(
        work: Value,
        record: Record,
        action: Action,
        step: Step,
        changed: Option<Connections>,
        placement: Arc<dyn Placement>,
    ) -> Result<Self> {
        let authority = record
            .authority
            .clone()
            .context("placement authority missing")?;
        let name = record.name.clone();
        let sandbox = record.sandbox_id.clone().context("no recorded sandbox")?;
        let task = tokio::spawn(async move {
            match step {
                Step::Start => {
                    super::placement::start(placement.as_ref(), &authority, &name, &sandbox)
                        .await?;
                    if let Some(connections) = changed {
                        connections
                            .attach_before_boot(placement.as_ref(), &authority, &name, &sandbox)
                            .await;
                    }
                    Ok(None)
                }
                Step::Stop => match placement.stop(&authority, &name, &sandbox).await {
                    Ok(stopped) => Ok(Some(stopped.phase)),
                    Err(_)
                        if action == Action::Stop
                            && placement.sandbox(&authority, &name).await?.is_none() =>
                    {
                        Ok(None)
                    }
                    Err(error) => Err(error),
                },
            }
        });
        Ok(Self {
            work,
            record,
            action,
            step,
            task,
        })
    }

    fn current(&self, work: &Value, record: Option<&Record>) -> bool {
        let phase_matches = self.work["phase"] == work["phase"]
            || (self.action == Action::Stop
                && self.work["phase"] == "idle"
                && work["phase"] == "stopping");
        record == Some(&self.record)
            && self.work["generation"] == work["generation"]
            && self.work["want"] == work["want"]
            && self.work["organizationId"] == work["organizationId"]
            && self.work["sandboxId"] == work["sandboxId"]
            && phase_matches
    }

    pub fn project(&self) -> &Value {
        &self.work["projectId"]
    }
}

impl Owner {
    pub(in crate::sandbox_owner) fn begin_workspace_step(
        &mut self,
        work: &Value,
        action: Action,
    ) -> Result<()> {
        let key = workspace_key(text(work, "projectId")?);
        work["generation"].as_i64().context("generation")?;
        // A remote mutation may have committed even if its local future is cancelled.
        // Keep the key until completion before considering a changed desired state.
        if self.workspace_steps.contains_key(&key) {
            return Ok(());
        }
        let record = self.store.get(&key)?.clone();
        let step = if matches!(action, Action::Reboot | Action::Stop) {
            Step::Stop
        } else {
            Step::Start
        };
        let changed = (action == Action::Wake)
            .then(|| self.changed_while_asleep(work, &key))
            .flatten();
        let pending = Pending::new(
            work.clone(),
            record,
            action,
            step,
            changed,
            self.placement.clone(),
        )?;
        self.workspace_steps.insert(key, pending);
        Ok(())
    }

    pub(in crate::sandbox_owner) async fn advance_workspace_step(
        &mut self,
        work: &Value,
    ) -> Result<()> {
        let project = text(work, "projectId")?;
        let key = workspace_key(project);
        if !self
            .workspace_steps
            .get(&key)
            .is_some_and(|pending| pending.task.is_finished())
        {
            return Ok(());
        }
        let pending = self
            .workspace_steps
            .remove(&key)
            .context("workspace step missing")?;
        if !pending.current(work, self.store.records.get(&key)) {
            return Ok(());
        }
        let outcome = pending
            .task
            .await
            .context("workspace placement task failed")?;
        if pending.action != Action::Stop && self.defer_start(&key, work) {
            return Ok(());
        }
        let phase = match outcome {
            Ok(phase) => phase,
            Err(error) if pending.action != Action::Stop => {
                self.replaceable(&key, error).await?;
                let prior = self.store.records.get(&key).cloned();
                let generation = work["generation"].as_i64().context("generation")? + 1;
                return self.create_workspace(work, prior, generation).await;
            }
            Err(error) => return Err(error),
        };
        if pending.step == Step::Stop && pending.action == Action::Reboot {
            let next = Pending::new(
                pending.work,
                pending.record,
                pending.action,
                Step::Start,
                None,
                self.placement.clone(),
            )?;
            self.workspace_steps.insert(key, next);
            return Ok(());
        }
        let sandbox = pending
            .record
            .sandbox_id
            .as_deref()
            .context("no recorded sandbox")?;
        let generation = work["generation"].as_i64().context("generation")?;
        if pending.action == Action::Stop {
            self.api(
                json!({"action":"workspace_stopped", "projectId":project, "generation":generation}),
            )
            .await?;
            let phase = phase.map_or_else(|| "missing".to_owned(), |phase| format!("{phase:?}"));
            self.store.record(json!({"event":"workspace_stopped", "projectId":project, "sandboxId":sandbox, "generation":generation,"phase":phase}));
            return Ok(());
        }
        if pending.action == Action::Wake {
            self.store.record(json!({"event":"workspace_woke", "projectId":project, "sandboxId":sandbox,"generation":generation+1}));
        }
        self.boot_workspace(project, sandbox, generation + 1).await
    }
}
