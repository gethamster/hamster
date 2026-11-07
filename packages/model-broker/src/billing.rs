//! Optional hosted billing authority; terminal receipts survive delivery failures.
use crate::{authority::Authority, contract::Lease};
use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};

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
    pub(crate) outbox: PathBuf,
    pub(crate) delivery: tokio::sync::Mutex<()>,
}
impl Config {
    pub fn build(self) -> anyhow::Result<Arc<Billing>> {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            self.outbox_dir.is_absolute(),
            "billing outbox must be absolute"
        );
        std::fs::create_dir_all(&self.outbox_dir)?;
        std::fs::set_permissions(&self.outbox_dir, std::fs::Permissions::from_mode(0o700))?;
        let billing = Arc::new(Billing {
            authority: Authority::new(
                &self.url,
                &self.ca_pem,
                crate::config::private_file(&self.authority_file, 256)?,
            )?,
            outbox: self.outbox_dir,
            delivery: tokio::sync::Mutex::new(()),
        });
        let worker = billing.clone();
        tokio::spawn(async move {
            loop {
                if worker.flush().await.is_err() {
                    tracing::warn!("Hosted inference receipt delivery requires retry");
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        Ok(billing)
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
        let delivery = self.delivery.lock().await;
        let path = self.outbox.join(format!("{}.json", lease.call_id));
        let settled = self.outbox.join(format!("{}.settled", lease.call_id));
        if settled.exists() {
            let existing: Value = serde_json::from_slice(&std::fs::read(settled)?)?;
            ensure!(
                existing["units"] == units && existing["resourceId"] == lease.tenant_id,
                "conflicting settled inference receipt"
            );
            return Ok(());
        }
        let at = chrono::Utc::now();
        let value = json!({"resourceId":lease.tenant_id,"eventId":lease.call_id,"meter":"inference",
            "connectionOwnership":"platform","units":units,"periodStart":at,"periodEnd":at,"reservationId":lease.call_id});
        if path.exists() {
            let existing: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            ensure!(
                existing["units"] == value["units"]
                    && existing["resourceId"] == value["resourceId"],
                "conflicting inference receipt"
            );
        } else {
            let temporary = self.outbox.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(&serde_json::to_vec(&value)?)?;
            file.sync_all()?;
            std::fs::rename(temporary, &path)?;
            std::fs::File::open(&self.outbox)?.sync_all()?;
        }
        drop(delivery);
        self.flush().await
    }
    async fn flush(&self) -> anyhow::Result<()> {
        let _delivery = self.delivery.lock().await;
        for entry in std::fs::read_dir(&self.outbox)?
            .filter(|entry| {
                entry.is_err()
                    || entry.as_ref().is_ok_and(|entry| {
                        entry.path().extension().is_some_and(|ext| ext == "json")
                    })
            })
            .take(1000)
        {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let receipt: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            let _: Value = self
                .authority
                .post("/api/internal/billing/usage", &receipt)
                .await?;
            std::fs::rename(&path, path.with_extension("settled"))?;
            std::fs::File::open(&self.outbox)?.sync_all()?;
        }
        Ok(())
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
            outbox: directory.path().to_path_buf(),
            delivery: tokio::sync::Mutex::new(()),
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
