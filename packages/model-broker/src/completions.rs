//! The completion receipt that settles a model call's reservation in Studio.
//!
//! Studio restarts in a release. A receipt it could not take then used to be dropped,
//! and the call's reservation stayed charged until its deadline. The receipt now goes
//! through a durable outbox where the tenant has a directory for one, and is otherwise
//! sent again for a bounded time. Studio accepts the same receipt more than once.
use crate::{
    authority::{Refused, Unavailable},
    config::Tenant,
    contract::Completion,
    outbox::{Outbox, Settled},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use system_service_lifecycle::wait::{Call, Failed, Reach, Wait, ride_through};

const PATH: &str = "/internal/models/complete";

/// The tenant's completion outbox: a directory of its own under
/// `MODEL_BROKER_OUTBOX_DIR`, else beside the tenant's billing receipts. A tenant with
/// neither has no outbox, and its receipts are sent again in memory.
pub(crate) fn open(tenant_id: &str, billing: Option<&Path>) -> anyhow::Result<Option<Outbox>> {
    let directory = match std::env::var_os("MODEL_BROKER_OUTBOX_DIR") {
        Some(root) => {
            Some(PathBuf::from(root).join(format!("{:x}", Sha256::digest(tenant_id.as_bytes()))))
        }
        None => billing.map(|billing| billing.join("completions")),
    };
    directory
        .map(|directory| Outbox::open(directory, Settled::Remove))
        .transpose()
}

/// Delivers receipts a Studio restart or a broker restart left pending.
pub(crate) fn start(tenant: &Arc<Tenant>) {
    if tenant.completions.is_none() {
        return;
    }
    let tenant = tenant.clone();
    tokio::spawn(async move {
        loop {
            if let Some(outbox) = &tenant.completions
                && flush(&tenant, outbox).await.is_err()
            {
                tracing::warn!("Model completion receipt delivery requires retry");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// Settles the call `receipt` names. Never fabricates success or a refund: a receipt
/// Studio does not take leaves Studio's conservative reservation in place.
pub(crate) async fn settle(tenant: &Tenant, receipt: &Completion<'_>, error_code: Option<&str>) {
    let call_id = receipt.binding.call_id;
    let entry = json!({"receipt": receipt, "errorCode": error_code});
    let stored = match &tenant.completions {
        Some(outbox) => outbox
            .put(&call_id.to_string(), &entry, |existing| existing == &entry)
            .await
            .map(|()| outbox),
        None => Err(anyhow::anyhow!("no completion outbox")),
    };
    let delivered = match stored {
        // The worker sends it again if this first attempt fails.
        Ok(outbox) => flush(tenant, outbox).await,
        // No outbox, or its disk refused the entry: this task waits for Studio instead.
        Err(_) => {
            ride_through(Wait::CALLER, Call::Identified, || async {
                deliver(tenant, &entry).await.map_err(|error| Failed {
                    reach: if error.is::<Unavailable>() {
                        Reach::Unreached
                    } else {
                        Reach::Unknown
                    },
                    error,
                })
            })
            .await
        }
    };
    if delivered.is_err() {
        tracing::warn!(%call_id, "Model accounting needs reconciliation");
    }
}

async fn flush(tenant: &Tenant, outbox: &Outbox) -> anyhow::Result<()> {
    outbox
        .flush(|entry| async move { deliver(tenant, &entry).await })
        .await
}

/// Sends one stored receipt. Studio's refusal (a 4xx) is its final word on the receipt,
/// so the entry is settled and the refusal is logged for reconciliation.
async fn deliver(tenant: &Tenant, entry: &Value) -> anyhow::Result<()> {
    let sent = tenant
        .authority
        .post_with_error_code::<_, Value>(PATH, &entry["receipt"], entry["errorCode"].as_str())
        .await;
    match sent {
        Ok(_) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<Refused>()
                .is_some_and(|refused| refused.0.is_client_error()) =>
        {
            tracing::warn!(
                call_id = %entry["receipt"]["call_id"],
                %error,
                "Studio refused a model completion receipt; the call needs reconciliation"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{LeaseBinding, Outcome};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    fn tenant(studio: &MockServer, outbox: Option<Outbox>) -> Tenant {
        Tenant {
            billing: None,
            completions: outbox,
            id: "one".to_owned(),
            ingress_hash: String::new(),
            authority: crate::authority::Authority {
                client: reqwest::Client::new(),
                base: studio.uri(),
                token: zeroize::Zeroizing::new("authority-only".to_owned()),
            },
            connections: Vec::new(),
            capacity: Arc::new(tokio::sync::Semaphore::new(4)),
            rate: tokio::sync::Mutex::new(Vec::new()),
        }
    }

    fn receipt(call_id: uuid::Uuid) -> Completion<'static> {
        Completion {
            binding: LeaseBinding {
                tenant_id: "one",
                call_id,
                lease_id: uuid::Uuid::nil(),
                connection_id: uuid::Uuid::nil(),
                connection_revision: 1,
            },
            outcome: Outcome::Completed,
            output_bytes: 10,
            input_tokens: Some(3),
            output_tokens: Some(4),
        }
    }

    /// Studio restarts while a call ends: its proxy answers 503. The receipt waits in
    /// the outbox, a broker that restarts meanwhile still has it, and Studio gets it
    /// once it is back, with the error code the call ended with.
    #[tokio::test]
    async fn a_receipt_studio_could_not_take_is_delivered_after_studio_returns() {
        let directory = tempfile::tempdir().unwrap();
        let open = || Outbox::open(directory.path().join("completions"), Settled::Remove);
        let studio = MockServer::start().await;
        let down = Mock::given(method("POST"))
            .and(path(PATH))
            .respond_with(ResponseTemplate::new(503))
            .mount_as_scoped(&studio)
            .await;
        let call = uuid::Uuid::new_v4();
        let serving = tenant(&studio, Some(open().unwrap()));
        settle(&serving, &receipt(call), Some("timeout")).await;
        assert_eq!(std::fs::read_dir(open().unwrap().dir()).unwrap().count(), 1);
        drop(down);

        Mock::given(method("POST"))
            .and(path(PATH))
            .and(header("x-hamster-model-error-code", "timeout"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&studio)
            .await;
        let restarted = tenant(&studio, Some(open().unwrap()));
        let outbox = restarted.completions.as_ref().unwrap();
        flush(&restarted, outbox).await.unwrap();
        flush(&restarted, outbox).await.unwrap();
        assert_eq!(std::fs::read_dir(outbox.dir()).unwrap().count(), 0);
        let sent: Value = studio.received_requests().await.unwrap()[1]
            .body_json()
            .unwrap();
        assert_eq!(sent["call_id"], call.to_string());
        assert_eq!(sent["outcome"], "completed");
        assert_eq!(sent["output_tokens"], 4);
        studio.verify().await;
    }

    /// Studio's refusal is its answer: the receipt is not sent for ever.
    #[tokio::test]
    async fn a_receipt_studio_refuses_is_settled() {
        let directory = tempfile::tempdir().unwrap();
        let studio = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(PATH))
            .respond_with(ResponseTemplate::new(409))
            .expect(1)
            .mount(&studio)
            .await;
        let outbox = Outbox::open(directory.path().join("completions"), Settled::Remove).unwrap();
        let tenant = tenant(&studio, Some(outbox));
        settle(&tenant, &receipt(uuid::Uuid::new_v4()), None).await;
        let outbox = tenant.completions.as_ref().unwrap();
        flush(&tenant, outbox).await.unwrap();
        assert_eq!(std::fs::read_dir(outbox.dir()).unwrap().count(), 0);
        studio.verify().await;
    }

    /// A tenant with no outbox directory still waits out a Studio restart.
    #[tokio::test]
    async fn without_an_outbox_the_receipt_waits_for_studio() {
        let studio = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(PATH))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .mount(&studio)
            .await;
        Mock::given(method("POST"))
            .and(path(PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&studio)
            .await;
        settle(&tenant(&studio, None), &receipt(uuid::Uuid::new_v4()), None).await;
        studio.verify().await;
    }
}
