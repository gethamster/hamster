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
    outbox::Outbox,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use system_service_lifecycle::wait::{Call, Failed, Reach, Wait, ride_through};
use tokio::time::Instant;

const PATH: &str = "/internal/models/complete";

/// The directory of the tenant's completion outbox: one of its own under `root` (the
/// broker's `MODEL_BROKER_OUTBOX_DIR`), else beside the tenant's billing receipts. A
/// tenant with neither has no outbox, and its receipts are sent again in memory.
pub(crate) fn directory(
    tenant_id: &str,
    billing: Option<&Path>,
    root: Option<&Path>,
) -> Option<PathBuf> {
    match root {
        Some(root) => Some(root.join(format!("{:x}", Sha256::digest(tenant_id.as_bytes())))),
        None => billing.map(|billing| billing.join("completions")),
    }
}

/// Delivers receipts a Studio restart or a broker restart left pending, until `until`.
pub(crate) async fn deliver_pending(tenant: &Tenant, until: Instant) {
    if let Some(outbox) = &tenant.completions
        && flush(tenant, outbox, until).await.is_err()
    {
        tracing::warn!("Model completion receipt delivery requires retry");
    }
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
        Ok(outbox) => flush(tenant, outbox, Instant::now() + crate::reload::ROUND).await,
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

/// Sends this tenant's pending receipts; a receipt that names another tenant stays.
async fn flush(tenant: &Tenant, outbox: &Outbox, until: Instant) -> anyhow::Result<()> {
    outbox
        .flush(
            |entry| entry["receipt"]["tenant_id"] == tenant.binding.id.as_str(),
            |entry| async move { deliver(tenant, &entry).await },
            until,
        )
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
    use crate::{
        contract::{LeaseBinding, Outcome},
        outbox::Settled,
    };
    use std::sync::Arc;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    fn tenant(studio: &MockServer, outbox: Option<Outbox>) -> Tenant {
        let mut tenant = Tenant::fixture("one", studio.uri());
        tenant.completions = outbox.map(Arc::new);
        tenant
    }

    fn later() -> Instant {
        Instant::now() + std::time::Duration::from_secs(60)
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
        flush(&restarted, outbox, later()).await.unwrap();
        flush(&restarted, outbox, later()).await.unwrap();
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
        flush(&tenant, outbox, later()).await.unwrap();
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
