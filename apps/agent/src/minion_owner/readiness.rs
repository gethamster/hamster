//! A boot's readiness publication runs independently of lifecycle reconciliation.
use super::{Ready, Record, placement::Placement, route};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub(super) enum Outcome {
    Published(Duration),
    /// The agent serves another generation's binding.
    StaleBinding(crate::minion::Health),
    /// The agent answers but reports no binding: its thread image predates the
    /// minion health route, so it can never be ready.
    Unreported,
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
    /// Publishes the generation once the agent's health reported `served`, the
    /// binding it loaded (`None` when it reports none).
    pub async fn run(self, served: Option<crate::minion::Health>) -> Outcome {
        match self.publish(served).await {
            Ok(outcome) => outcome,
            Err(error) => Outcome::Rejected(error),
        }
    }

    async fn publish(&self, served: Option<crate::minion::Health>) -> Result<Outcome> {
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
        let Some(served) = served else {
            return Ok(Outcome::Unreported);
        };
        if uuid::Uuid::parse_str(binding).ok() != Some(served.binding_id) {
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
                let preparation = super::preparation::observe(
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
