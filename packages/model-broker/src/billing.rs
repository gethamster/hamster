//! Optional hosted billing authority; terminal receipts survive delivery failures.
use crate::{
    authority::Authority,
    contract::Lease,
    outbox::{Outbox, Settled},
};
use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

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
}
impl Config {
    /// `previous` is the tenant's billing before a reload; its outbox is kept when the
    /// directory is the same.
    pub fn build(self, previous: Option<&Billing>) -> anyhow::Result<Arc<Billing>> {
        ensure!(
            self.outbox_dir.is_absolute(),
            "billing outbox must be absolute"
        );
        Ok(Arc::new(Billing {
            authority: Authority::new(
                &self.url,
                &self.ca_pem,
                crate::config::private_file(&self.authority_file, 256)?,
            )?,
            outbox: Outbox::reopen(
                previous.map(|billing| &billing.outbox),
                self.outbox_dir,
                Settled::Archive,
            )?,
        }))
    }
}

/// Delivers receipts a billing outage or a broker restart left pending.
pub(crate) async fn deliver_pending(tenant: Arc<crate::config::Tenant>) {
    if let Some(billing) = &tenant.billing
        && billing.flush().await.is_err()
    {
        tracing::warn!("Hosted inference receipt delivery requires retry");
    }
}
impl Billing {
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
        self.flush().await
    }
    async fn flush(&self) -> anyhow::Result<()> {
        self.outbox
            .flush(|receipt| async move {
                let _: Value = self
                    .authority
                    .post("/api/internal/billing/usage", &receipt)
                    .await?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    #[tokio::test]
    async fn failed_receipt_delivery_is_durable_and_acknowledged_once() {
        let server = MockServer::start().await;
        let directory = tempfile::tempdir().unwrap();
        let billing = Billing {
            authority: Authority {
                client: reqwest::Client::new(),
                base: server.uri(),
                token: zeroize::Zeroizing::new("local-fixture".into()),
            },
            outbox: Arc::new(Outbox::at(directory.path().to_path_buf(), Settled::Archive)),
        };
        // Archived receipts must not consume the pending-delivery batch.
        for n in 0..1001 {
            std::fs::write(directory.path().join(format!("archive-{n}.settled")), b"{}").unwrap();
        }
        let id = uuid::Uuid::new_v4();
        let pending = directory.path().join(format!("{id}.json"));
        std::fs::write(
            &pending,
            serde_json::to_vec(&json!({"eventId":id,"units":3})).unwrap(),
        )
        .unwrap();
        assert!(billing.flush().await.is_err());
        assert!(pending.exists());
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/usage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"recorded":true})))
            .expect(1)
            .mount(&server)
            .await;
        billing.flush().await.unwrap();
        billing.flush().await.unwrap();
        assert!(!pending.exists());
        assert!(pending.with_extension("settled").exists());
        server.verify().await;
    }
}
