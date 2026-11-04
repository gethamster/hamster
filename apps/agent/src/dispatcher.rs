//! One native handler cadence; Studio owns due times, timezone, leases and revocable grants.
use adam::channel::{
    compiled_channel::Channel,
    define_channel::{ChannelDefinition, define_channel},
};
use anyhow::ensure;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::Future, sync::OnceLock, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignalsIngestCounts {
    scanned: u64,
    queued: u64,
    suppressed: u64,
    deferred: u64,
}

async fn dispatch_due_work<B, BF, C, CF>(
    broker: B,
    mut claims: C,
    ingestion_timeout: Duration,
) -> anyhow::Result<()>
where
    B: FnOnce(&'static str, Value) -> BF,
    BF: Future<Output = anyhow::Result<Value>>,
    C: FnMut(&'static str) -> CF,
    CF: Future<Output = anyhow::Result<()>>,
{
    let ingestion = tokio::time::timeout(
        ingestion_timeout,
        broker("signals.ingest", json!({"limit":20})),
    )
    .await
    .map_err(anyhow::Error::from)
    .and_then(|response| response)
    .and_then(|value| {
        let counts: SignalsIngestCounts = serde_json::from_value(value)?;
        ensure!(
            [
                counts.scanned,
                counts.queued,
                counts.suppressed,
                counts.deferred
            ]
            .iter()
            .all(|count| *count <= 5000),
            "Signals ingestion count exceeds bounds"
        );
        Ok(())
    });
    if ingestion.is_err() {
        // A timed-out ingest may have committed. Its owning cursor/replay identity is retained;
        // never reset or compensate it. No provider body enters native diagnostics or model input.
        tracing::warn!("Signals ingestion will retry; continuing ordinary work claims");
    }
    claims("invocation.claim").await?;
    claims("routine.claim").await
}

pub fn work_channel() -> Channel {
    static CHANNEL: OnceLock<Channel> = OnceLock::new();
    CHANNEL
        .get_or_init(|| {
            let base = define_channel(
                // Manifest identity only. Routine admission is confined to receive().
                ChannelDefinition::<()>::new(vec![adam::channel::routes::post(
                    "/internal/channels/work",
                    |_, _| async {
                        Ok(adam::channel::http::ChannelResponse::new(
                            http::StatusCode::NOT_FOUND,
                        ))
                    },
                )])
                .audience(|_| Ok(adam_protocol::ChannelAudience::Private))
                .receive(|input, ctx| async move {
                    let capability = if input.target["binding"]["provider"] == "invocation" {
                        "invocation.bind"
                    } else {
                        "routine.bind"
                    };
                    crate::channels::backend::native_receive("work", input, ctx, capability).await
                }),
            );
            crate::channels::work_continuation::attach(crate::channels::prewarm::attach_route(
                base, "work",
            ))
        })
        .clone()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Claim {
    runtime_owner: Option<crate::client::RuntimeOwner>,
    invocation_id: String,
    #[serde(default)]
    lease_id: Option<String>,
    #[serde(default)]
    reconcile_only: bool,
    #[serde(default)]
    recovery_candidate: bool,
    action: String,
    #[serde(default)]
    routine_id: Option<String>,
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    auth: Option<adam_protocol::SessionAuthContext>,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    context: Value,
}

async fn dispatch_claims(capability: &str) -> anyhow::Result<()> {
    let allow_model = crate::channels::prewarm::budgeted_work_admission_enabled();
    let response = crate::client::StudioClient::broker_execute(
        capability,
        json!({"limit":20,"leaseSeconds":120,"allowModel":allow_model}),
    )
    .await?;
    let claims: Vec<Claim> = serde_json::from_value(response["claims"].clone())?;
    ensure!(claims.len() <= 20, "Invocation claim bound exceeded");
    for mut claim in claims {
        if ["agent.invoke", "agent.continue"].contains(&claim.action.as_str()) {
            require_claim_owner(&claim)?;
            ensure!(allow_model, "Model budget wrapper is not installed");
            if claim.reconcile_only {
                match recover_model_claim(&claim).await {
                    Ok(Some(recovered)) => claim = recovered,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(invocation_id=%claim.invocation_id,error=%error,"Native work observation will retry without resending input");
                        continue;
                    }
                }
            }
            if let Err(error) = dispatch_model(&claim).await {
                tracing::warn!(invocation_id=%claim.invocation_id,error=%error,"Native work dispatch requires original-session reconciliation");
            }
            continue;
        }
        let operation = if claim.reconcile_only {
            "invocation.reconcile"
        } else {
            "invocation.execute"
        };
        let result = crate::client::StudioClient::broker_execute(
            operation,
            json!({"invocationId":claim.invocation_id,"leaseId":claim.lease_id}),
        )
        .await;
        if let Err(error) = result {
            // The owning broker persisted the uncertain outcome. Never allocate another operation.
            tracing::warn!(invocation_id=%claim.invocation_id,error=%error,"Invocation dispatch requires reconciliation");
        }
    }
    Ok(())
}
async fn recover_model_claim(claim: &Claim) -> anyhow::Result<Option<Claim>> {
    let conversation = claim
        .conversation_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Missing durable work conversation"))?;
    let auth = claim
        .auth
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Missing original work authority"))?;
    let observation = crate::channels::prewarm::observe_session(
        conversation,
        claim.session_id.as_deref(),
        &claim.invocation_id,
        auth,
    )
    .await?;
    if claim.recovery_candidate && observation["nativeInputObserved"] == false {
        let recovered = crate::client::StudioClient::broker_execute("invocation.recover", json!({
            "invocationId":claim.invocation_id,"conversationId":conversation,"operationId":claim.invocation_id,
            "leaseId":claim.lease_id,"observation":observation,
        })).await?;
        let recovered: Claim = serde_json::from_value(recovered)?;
        ensure!(
            recovered.invocation_id == claim.invocation_id
                && recovered.conversation_id == claim.conversation_id
                && !recovered.reconcile_only,
            "Native recovery changed durable work identity"
        );
        require_claim_owner(&recovered)?;
        return Ok(Some(recovered));
    }
    // A committed input fence is uncertain even when the stream has not projected a message yet.
    if let Some(session) = &claim.session_id {
        crate::client::StudioClient::broker_execute(
            "invocation.observe",
            json!({"invocationId":claim.invocation_id,"sessionId":session,"observation":observation}),
        )
        .await?;
    }
    Ok(None)
}

fn require_claim_owner(claim: &Claim) -> anyhow::Result<()> {
    claim
        .runtime_owner
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Native work has no runtime owner"))?
        .require_self()
}

async fn dispatch_model(claim: &Claim) -> anyhow::Result<()> {
    require_claim_owner(claim)?;
    let conversation = claim
        .conversation_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Missing durable work conversation"))?;
    let lease = claim
        .lease_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Missing work lease"))?;
    let auth = claim
        .auth
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Missing server-issued work authority"))?;
    uuid::Uuid::parse_str(conversation)?;
    uuid::Uuid::parse_str(&claim.invocation_id)?;
    ensure!(
        claim.prompt.len() <= 64 * 1024,
        "Work prompt exceeds bounds"
    );
    let capability = if claim.routine_id.is_some() {
        "routine.bind"
    } else {
        "invocation.bind"
    };
    let provider = if claim.routine_id.is_some() {
        "routine"
    } else {
        "invocation"
    };
    let binding = json!({"provider":provider,"routineId":claim.routine_id,"invocationId":claim.invocation_id,"leaseId":lease,"conversationId":conversation});
    let state=json!({"conversationId":conversation,"invocationId":claim.invocation_id,"operationId":claim.invocation_id,"binding":binding,"context":claim.context}).as_object().unwrap().clone();
    let session = crate::channels::prewarm::ensure_session(
        "work",
        conversation,
        &claim.invocation_id,
        auth,
        state,
        capability,
        binding.clone(),
    )
    .await?;
    let instruction = format!(
        "Authorized durable invocation ID: {}. Use invocation.finish with this exact ID and actual versioned source evidence when the requested abstract work is complete. Do not claim acceptance, release, or asynchronous delivery completion from an assistant reply. Human questions must use the existing native ask_question continuation.",
        claim.invocation_id
    );
    crate::channels::prewarm::dispatch_session(
        "work",
        conversation,
        &session,
        &claim.invocation_id,
        auth,
        adam_protocol::UserContent::Text(claim.prompt.clone()),
        vec![claim.context.to_string(), instruction],
        capability,
        binding.clone(),
    )
    .await?;
    let mut receipt = binding;
    receipt["sessionId"] = json!(session);
    crate::client::StudioClient::broker_execute(
        if claim.routine_id.is_some() {
            "routine.complete"
        } else {
            "invocation.dispatched"
        },
        receipt,
    )
    .await?;
    Ok(())
}
async fn cancel_inactive() -> anyhow::Result<()> {
    let mut cursor: Option<String> = None;
    // A bounded paged scan rotates through durable identities; an early page cannot starve later rows.
    for _ in 0..100 {
        let response = crate::client::StudioClient::broker_execute(
            "invocation.cancellations",
            json!({"afterId":cursor}),
        )
        .await?;
        let cancellations = response["cancellations"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Invalid cancellation page"))?;
        ensure!(
            cancellations.len() <= 100,
            "Cancellation page exceeds bound"
        );
        for item in cancellations {
            let owner: crate::client::RuntimeOwner =
                serde_json::from_value(item["runtimeOwner"].clone())?;
            owner.require_self()?;
            let id = item["invocationId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing invocation identity"))?;
            let address = item["conversationId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing cancellation address"))?;
            let session = item["sessionId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing cancellation session"))?;
            let auth: adam_protocol::SessionAuthContext =
                serde_json::from_value(item["auth"].clone())?;
            match crate::channels::prewarm::cancel_session(
                address,
                session,
                &format!("cancel:{id}"),
                &auth,
            )
            .await
            {
                Ok(()) => {
                    if let Err(error) = crate::client::StudioClient::broker_execute(
                        "invocation.cancelled",
                        json!({"invocationId":id,"conversationId":address,"sessionId":session}),
                    )
                    .await
                    {
                        tracing::warn!(invocation_id=%id,error=%error,"Native cancellation receipt will retry");
                    }
                }
                Err(error) => {
                    tracing::warn!(invocation_id=%id,error=%error,"Exact native cancellation will retry")
                }
            }
        }
        cursor = response["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            return Ok(());
        }
    }
    anyhow::bail!("Cancellation scan exceeded its bounded pages")
}

/// Channel flushes are independent of work claims; each failure retries next tick without
/// starving claims, and the first one still fails the tick so operator-required states surface.
async fn claim_despite_flushes<W>(
    flushes: impl IntoIterator<Item = (&'static str, anyhow::Result<()>)>,
    work: W,
) -> anyhow::Result<()>
where
    W: Future<Output = anyhow::Result<()>>,
{
    let mut first = None;
    for (channel, result) in flushes {
        if let Err(error) = result {
            tracing::warn!(channel, error=%error, "Channel flush will retry; continuing ordinary work claims");
            first.get_or_insert(error);
        }
    }
    work.await?;
    first.map_or(Ok(()), Err)
}

pub async fn dispatch(args: Box<dyn adam::ScheduleHandlerArgs>) -> anyhow::Result<()> {
    cancel_inactive().await?;
    crate::client::StudioClient::broker_execute("invocation.completions", json!({})).await?;
    let flushes = [
        ("observations", crate::channels::observations::flush().await),
        ("ingress", crate::channels::ingress::flush().await),
        ("deliveries", crate::channels::deliveries::flush().await),
        ("outreach", crate::channels::outreach::flush().await),
    ];
    claim_despite_flushes(flushes, async {
        dispatch_due_work(
            crate::client::StudioClient::broker_execute,
            dispatch_claims,
            Duration::from_secs(10),
        )
        .await?;
        super::channels::email::poll(&*args).await
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, future::ready};

    #[tokio::test]
    async fn signals_ingestion_runs_once_and_failures_do_not_starve_claims() {
        for response in [
            Ok(json!({"scanned":20,"queued":1,"suppressed":0,"deferred":0})),
            Err(anyhow::anyhow!("private provider error sentinel")),
            Ok(json!({"scanned":-1,"queued":0,"suppressed":0,"deferred":0})),
            Ok(json!({"scanned":5001,"queued":0,"suppressed":0,"deferred":0})),
            Ok(json!({"scanned":0,"queued":0,"suppressed":0,"deferred":0,"payload":"private"})),
        ] {
            let calls = RefCell::new(Vec::new());
            dispatch_due_work(
                |capability, arguments| {
                    calls.borrow_mut().push(capability);
                    assert_eq!(arguments, json!({"limit":20}));
                    ready(response)
                },
                |capability| {
                    calls.borrow_mut().push(capability);
                    ready(Ok(()))
                },
                Duration::from_secs(10),
            )
            .await
            .unwrap();
            assert_eq!(
                calls.into_inner(),
                ["signals.ingest", "invocation.claim", "routine.claim"]
            );
        }
    }

    #[tokio::test]
    async fn ordinary_claim_failure_keeps_existing_dispatch_semantics() {
        let calls = RefCell::new(Vec::new());
        let result = dispatch_due_work(
            |_, _| ready(Err(anyhow::anyhow!("ingestion unavailable"))),
            |capability| {
                calls.borrow_mut().push(capability);
                ready(Err(anyhow::anyhow!("ordinary claim unavailable")))
            },
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(
            result.unwrap_err().to_string(),
            "ordinary claim unavailable"
        );
        assert_eq!(calls.into_inner(), ["invocation.claim"]);
    }

    #[tokio::test]
    async fn failing_channel_flush_still_claims_and_returns_first_error() {
        let claimed = RefCell::new(false);
        let result = claim_despite_flushes(
            [
                (
                    "observations",
                    Err(anyhow::anyhow!("operator reconciliation required")),
                ),
                ("ingress", Ok(())),
                ("deliveries", Err(anyhow::anyhow!("delivery unavailable"))),
            ],
            async {
                *claimed.borrow_mut() = true;
                Ok(())
            },
        )
        .await;
        assert!(claimed.into_inner());
        assert_eq!(
            result.unwrap_err().to_string(),
            "operator reconciliation required"
        );
    }

    #[tokio::test]
    async fn pending_ingestion_times_out_before_independent_claims() {
        let calls = RefCell::new(Vec::new());
        tokio::time::timeout(
            Duration::from_secs(1),
            dispatch_due_work(
                |capability, arguments| {
                    calls.borrow_mut().push(capability);
                    assert_eq!(arguments, json!({"limit":20}));
                    std::future::pending::<anyhow::Result<Value>>()
                },
                |capability| {
                    calls.borrow_mut().push(capability);
                    ready(Ok(()))
                },
                Duration::from_millis(5),
            ),
        )
        .await
        .expect("pending ingestion starved independent claims")
        .unwrap();
        assert_eq!(
            calls.into_inner(),
            ["signals.ingest", "invocation.claim", "routine.claim"]
        );
    }
}
