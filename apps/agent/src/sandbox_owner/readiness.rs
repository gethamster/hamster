//! A boot's readiness publication runs independently of lifecycle reconciliation.
use super::{Ready, Record, SERVED_BINDING, placement::Placement, route};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub(super) enum Outcome {
    Published(Duration),
    CommandFailed(anyhow::Error),
    StaleBinding(crate::minion::Binding),
    Rejected(anyhow::Error),
    PublishFailed(anyhow::Error),
}

pub(super) struct Publication {
    pub record: Option<Record>,
    pub ready: Ready,
    pub placement: Arc<dyn Placement>,
    pub http: reqwest::Client,
    pub identity: system_identity::ServiceClient,
    pub system_url: String,
    pub reservation: Option<route::Reservation>,
}

impl Publication {
    /// Ends when the entry reports that this generation's agent stopped, with what it
    /// recorded (`boot::STOPPED_SCRIPT`). A command that fails tells nothing: it waits
    /// for the next check. Never ends for a boot with no record or placement authority.
    pub async fn stopped(&self) -> String {
        let Some((record, authority)) = self
            .record
            .as_ref()
            .and_then(|record| Some((record, record.authority.as_ref()?)))
        else {
            return std::future::pending().await;
        };
        let (sandbox, _) = self.ready.booted();
        let generation = self.ready.generation().to_string();
        loop {
            tokio::time::sleep(super::boot::STOP_CHECK).await;
            let command = ["/bin/sh", "-c", super::boot::STOPPED_SCRIPT, "stopped"]
                .map(str::to_owned)
                .into_iter()
                .chain([generation.clone()])
                .collect();
            if let Ok(report) = self
                .placement
                .capture(authority, &record.name, sandbox, command)
                .await
            {
                let report = String::from_utf8_lossy(&report);
                if !report.trim().is_empty() {
                    return report.into_owned();
                }
            }
        }
    }

    pub async fn run(self) -> Outcome {
        match self.publish().await {
            Ok(outcome) => outcome,
            Err(error) => Outcome::Rejected(error),
        }
    }

    async fn publish(&self) -> Result<Outcome> {
        let record = self
            .record
            .as_ref()
            .context("readiness record is missing")?;
        let (sandbox, binding) = self.ready.booted();
        ensure!(
            record.generation == Some(self.ready.generation())
                && record.binding_id.as_deref() == Some(binding)
                && record.sandbox_id.as_deref() == Some(sandbox),
            "readiness record differs from the booted generation"
        );
        let authority = record
            .authority
            .as_ref()
            .context("placement authority missing")?;
        let served = self
            .placement
            .capture(
                authority,
                &record.name,
                sandbox,
                vec!["/bin/cat".into(), SERVED_BINDING.into()],
            )
            .await
            .and_then(|bytes| {
                serde_json::from_slice::<crate::minion::Binding>(&bytes).context("served binding")
            });
        let served = match served {
            Ok(served) => served,
            Err(error) => return Ok(Outcome::CommandFailed(error)),
        };
        if !uuid::Uuid::parse_str(binding).is_ok_and(|binding| binding == served.binding_id)
            || u64::try_from(self.ready.generation()).ok() != Some(served.generation)
            || served.sandbox_id != sandbox
            || served.sandbox_name != record.name
        {
            return Ok(Outcome::StaleBinding(served));
        }
        let reservation = self
            .reservation
            .as_ref()
            .context("readiness route is missing")?;
        ensure!(
            reservation.activate(route::Route {
                port: record.port,
                verify_key: record.verify_key.clone().context("no verify key")?,
                principal: record
                    .system_principal
                    .clone()
                    .context("no System principal")?,
            }),
            "readiness route was superseded"
        );
        let body = match &self.ready {
            Ready::Thread {
                thread, generation, ..
            } => {
                let preparation = super::delivery::preparation::observe(
                    self.placement.as_ref(),
                    authority,
                    &record.name,
                    sandbox,
                )
                .await;
                json!({"action":"ready","threadId":thread,"generation":generation,
                    "dependencyPreparation":preparation})
            }
            Ready::Workspace {
                project,
                generation,
                ..
            } => {
                json!({"action":"workspace_ready","projectId":project,"generation":generation})
            }
        };
        // Preparation can wait on the guest. Recheck the reservation before
        // publishing; Studio independently fences the exact starting generation.
        ensure!(reservation.current(), "readiness route was superseded");
        Ok(
            match api(&self.http, &self.identity, &self.system_url, body).await {
                Ok(_) => Outcome::Published(self.ready.elapsed()),
                Err(error) => Outcome::PublishFailed(error),
            },
        )
    }
}

pub(super) async fn api(
    http: &reqwest::Client,
    identity: &system_identity::ServiceClient,
    system_url: &str,
    body: Value,
) -> Result<Value> {
    let response = http
        .post(format!(
            "{}/internal/team/minions/lifecycle",
            system_url.trim_end_matches('/')
        ))
        .bearer_auth(identity.bearer().await?)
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
        anyhow::bail!("lifecycle {} returned {status}: {detail}", body["action"]);
    }
    Ok(response.json().await?)
}
