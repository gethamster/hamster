//! Optional hosted billing authority; terminal receipts survive delivery failures.
use crate::{
    authority::{self, Authority},
    contract::Lease,
    outbox::{Outbox, Outboxes, Settled},
};
use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use tokio::time::Instant;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub url: String,
    pub ca_pem: String,
    pub authority_file: PathBuf,
    pub outbox_dir: PathBuf,
}

pub(crate) struct Billing {
    pub(crate) authority: Authority,
    pub(crate) outbox: Arc<Outbox>,
    /// The tenant whose receipts this billing delivers: a receipt names it in `resourceId`.
    pub(crate) tenant: String,
}
/// What a configuration says about a tenant's billing, checked.
#[derive(PartialEq)]
pub(crate) struct Binding {
    pub authority: authority::Binding,
    pub outbox_dir: PathBuf,
}
impl Config {
    /// Checks this billing against the authority files already read; opens nothing.
    pub fn validate(self, authorities: &crate::config::Authorities) -> anyhow::Result<Binding> {
        ensure!(
            crate::config::is_normal_directory(&self.outbox_dir),
            "billing outbox must be an absolute path in normal form"
        );
        Ok(Binding {
            authority: authority::Binding::new(
                &self.url,
                &self.ca_pem,
                crate::config::authority(authorities, &self.authority_file)?,
            )?,
            outbox_dir: self.outbox_dir,
        })
    }
}
impl Billing {
    pub fn shared(
        directory: &std::path::Path,
        tenant: &str,
        outboxes: &Outboxes,
    ) -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            authority: crate::sessions::shared_billing()
                .map_err(|_| anyhow::anyhow!("platform billing is required"))?
                .clone(),
            outbox: outboxes.get(directory, tenant, Settled::Archive)?,
            tenant: tenant.to_owned(),
        }))
    }
    pub fn start(
        binding: &Binding,
        tenant: &str,
        outboxes: &Outboxes,
    ) -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            authority: Authority::new(&binding.authority)?,
            outbox: outboxes.get(&binding.outbox_dir, tenant, Settled::Archive)?,
            tenant: tenant.to_owned(),
        }))
    }
    /// Delivers receipts a billing outage or a broker restart left pending, until `until`.
    /// A refusal is logged by the outbox, once per receipt; only another failure is a retry.
    pub async fn deliver_pending(&self, until: Instant) {
        if let Err(error) = self.flush(until).await
            && !crate::authority::is_refusal(&error)
        {
            tracing::warn!("Hosted inference receipt delivery requires retry");
        }
    }
    pub async fn reserve(&self, lease: &Lease) -> anyhow::Result<()> {
        let units = lease
            .max_input_bytes
            .checked_add(lease.max_output_tokens)
            .context("token reservation overflow")?;
        let _: Value = self
            .authority
            .post(
                "/api/internal/billing/reservations",
                &json!({
                    "resourceId":lease.tenant_id,"requestId":lease.call_id,"meter":"inference",
                    "connectionOwnership":"platform","units":units,
                }),
            )
            .await?;
        Ok(())
    }
    /// Stores this call's receipt, then sends what is pending. An error means the receipt
    /// could not be stored; one that fails to deliver stays pending for the next round.
    pub async fn receipt(&self, lease: &Lease, usage: (u64, u64)) -> anyhow::Result<()> {
        let units = usage
            .0
            .checked_add(usage.1)
            .context("token usage overflow")?;
        let at = chrono::Utc::now();
        let value = json!({"resourceId":lease.tenant_id,"eventId":lease.call_id,"meter":"inference",
            "connectionOwnership":"platform","units":units,"periodStart":at,"periodEnd":at,"reservationId":lease.call_id});
        self.outbox
            .put(&lease.call_id.to_string(), &value, |existing| {
                existing["units"] == value["units"] && existing["resourceId"] == value["resourceId"]
            })
            .await
            .context("conflicting inference receipt")?;
        // The outbox logs a refusal against the receipt it refused, which can be an earlier
        // call's, so the flush's outcome is not this call's.
        self.deliver_pending(Instant::now() + crate::reload::ROUND)
            .await;
        Ok(())
    }
    /// Sends this tenant's pending receipts; a receipt that names another tenant stays.
    async fn flush(&self, until: Instant) -> anyhow::Result<()> {
        self.outbox
            .flush(
                |receipt| receipt["resourceId"] == self.tenant.as_str(),
                |receipt| async move {
                    let _: Value = self
                        .authority
                        .post("/api/internal/billing/usage", &receipt)
                        .await?;
                    Ok(())
                },
                until,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{contract::Lease, tests::Logs};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_partial_json, method, path},
    };

    /// Tenant "one"'s billing, delivering to `server` from the outbox at `directory`.
    fn billing(server: &MockServer, directory: &std::path::Path) -> Billing {
        Billing {
            authority: Authority {
                client: reqwest::Client::new(),
                base: server.uri(),
                token: zeroize::Zeroizing::new("local-fixture".into()),
            },
            outbox: Arc::new(Outbox::open(directory.to_path_buf(), Settled::Archive).unwrap()),
            tenant: "one".to_owned(),
        }
    }

    /// A receipt the authority cannot take stays pending and is delivered once later. A
    /// receipt in the directory that names another tenant is never sent by this one.
    #[tokio::test]
    async fn failed_receipt_delivery_is_durable_and_acknowledged_once() {
        let server = MockServer::start().await;
        let directory = tempfile::tempdir().unwrap();
        let billing = billing(&server, directory.path());
        let later = || Instant::now() + std::time::Duration::from_secs(60);
        // Archived receipts must not consume the pending-delivery batch.
        for n in 0..1001 {
            std::fs::write(directory.path().join(format!("archive-{n}.settled")), b"{}").unwrap();
        }
        let id = uuid::Uuid::new_v4();
        let pending = directory.path().join(format!("{id}.json"));
        std::fs::write(
            &pending,
            serde_json::to_vec(&json!({"resourceId":"one","eventId":id,"units":3})).unwrap(),
        )
        .unwrap();
        let foreign = directory
            .path()
            .join(format!("{}.json", uuid::Uuid::new_v4()));
        std::fs::write(
            &foreign,
            serde_json::to_vec(&json!({"resourceId":"other","units":5})).unwrap(),
        )
        .unwrap();
        assert!(billing.flush(later()).await.is_err());
        assert!(pending.exists());
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/usage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"recorded":true})))
            .expect(1)
            .mount(&server)
            .await;
        billing.flush(later()).await.unwrap();
        billing.flush(later()).await.unwrap();
        assert!(!pending.exists());
        assert!(pending.with_extension("settled").exists());
        assert!(foreign.exists());
        server.verify().await;
    }

    /// A refused receipt is logged against the call it belongs to. A receipt an earlier
    /// call left refused is not reported as the call now writing its own, and that call's
    /// receipt, once stored, is not an accounting failure of its call.
    #[tokio::test]
    async fn a_refused_receipt_is_logged_against_its_own_call() {
        let server = MockServer::start().await;
        let directory = tempfile::tempdir().unwrap();
        let billing = billing(&server, directory.path());
        let (earlier, current) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/usage"))
            .and(body_partial_json(json!({"eventId":earlier})))
            .respond_with(ResponseTemplate::new(422))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/usage"))
            .and(body_partial_json(json!({"eventId":current})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"recorded":true})))
            .expect(1)
            .mount(&server)
            .await;
        let refused = directory.path().join(format!("{earlier}.json"));
        std::fs::write(
            &refused,
            serde_json::to_vec(&json!({"resourceId":"one","eventId":earlier,"units":3})).unwrap(),
        )
        .unwrap();
        let lease: Lease = serde_json::from_value(json!({
            "tenant_id":"one","call_id":current,"lease_id":uuid::Uuid::new_v4(),
            "organization_id":uuid::Uuid::new_v4(),"actor_id":uuid::Uuid::new_v4(),
            "conversation_id":uuid::Uuid::new_v4(),"session_id":"session","invocation_id":null,
            "provider":"openai.responses","model_id":"gpt-test",
            "connection_id":uuid::Uuid::new_v4(),"connection_revision":1,
            "budget_kind":"bounded_calls","deadline_unix_ms":0,"max_input_bytes":1024,
            "max_output_bytes":4096,"max_output_tokens":12,
        }))
        .unwrap();
        let logs = Logs::capture();
        billing.receipt(&lease, (2, 3)).await.unwrap();
        let lines = logs.lines("The authority refused a receipt");
        assert_eq!(lines.len(), 1, "{lines:#?}");
        assert!(
            lines[0].contains(&earlier.to_string()) && !lines[0].contains(&current.to_string()),
            "{lines:#?}"
        );
        assert!(refused.exists(), "a refused receipt stays pending");
        assert!(directory.path().join(format!("{current}.settled")).exists());
        server.verify().await;
    }

    /// A receipt the authority keeps refusing is logged when it is first refused, not in
    /// every round that tries it again, and once more when the authority takes it.
    #[tokio::test]
    async fn a_receipt_refused_round_after_round_is_logged_once() {
        let server = MockServer::start().await;
        let directory = tempfile::tempdir().unwrap();
        let billing = billing(&server, directory.path());
        let id = uuid::Uuid::new_v4();
        std::fs::write(
            directory.path().join(format!("{id}.json")),
            serde_json::to_vec(&json!({"resourceId":"one","eventId":id,"units":3})).unwrap(),
        )
        .unwrap();
        let refusing = Mock::given(method("POST"))
            .and(path("/api/internal/billing/usage"))
            .respond_with(ResponseTemplate::new(422))
            .expect(3)
            .mount_as_scoped(&server)
            .await;
        let logs = Logs::capture();
        let later = || Instant::now() + std::time::Duration::from_secs(60);
        for _ in 0..3 {
            billing.deliver_pending(later()).await;
        }
        drop(refusing);
        let retried = logs.lines("requires retry");
        assert!(retried.is_empty(), "{retried:#?}");
        let refused = logs.lines("The authority refused a receipt");
        assert_eq!(refused.len(), 1, "{refused:#?}");
        assert!(
            refused[0].contains(&id.to_string()) && refused[0].contains("422"),
            "{refused:#?}"
        );
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/usage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"recorded":true})))
            .mount(&server)
            .await;
        billing.flush(later()).await.unwrap();
        assert_eq!(logs.lines("The authority refused a receipt").len(), 1);
        assert_eq!(
            logs.lines("The authority accepted a receipt it had refused")
                .len(),
            1
        );
    }
}
